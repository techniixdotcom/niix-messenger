const JPEG_START: [u8; 3] = [0xFF, 0xD8, 0xFF];
const PNG_START: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const PNG_KEPT: [&[u8; 4]; 15] = [
    b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT", b"bKGD", b"pHYs",
    b"acTL", b"fcTL", b"fdAT",
];
const BOX_PARENTS: [&[u8; 4]; 5] = [b"moov", b"trak", b"mdia", b"edts", b"moof"];
const MAX_BOX_DEPTH: u8 = 8;

pub fn wanted(image: bool, mime: &str) -> bool {
    image || mime.starts_with("image/") || mime.starts_with("video/")
}

pub fn neutral_name(name: &str, mime: &str) -> String {
    let stem = if mime.starts_with("video/") { "video" } else { "image" };
    let extension = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| (1..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()));
    match extension {
        Some(extension) => format!("{stem}.{extension}"),
        None => stem.to_owned(),
    }
}

pub fn clean(data: &mut Vec<u8>) {
    if data.starts_with(&JPEG_START) {
        if let Some(cleaned) = clean_jpeg(data) {
            *data = cleaned;
        }
    } else if data.starts_with(PNG_START) {
        if let Some(cleaned) = clean_png(data) {
            *data = cleaned;
        }
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP".as_slice()) {
        if let Some(cleaned) = clean_webp(data) {
            *data = cleaned;
        }
    } else if data.get(4..8) == Some(b"ftyp".as_slice()) {
        clean_boxes(data);
    }
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn be64(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

fn sized(data: &[u8], at: usize, bytes: usize) -> Option<u64> {
    match bytes {
        0 => Some(0),
        2 => be16(data, at).map(u64::from),
        4 => be32(data, at).map(u64::from),
        8 => be64(data, at),
        _ => None,
    }
}

fn orientation(exif: &[u8]) -> Option<u16> {
    let tiff = exif.strip_prefix(b"Exif\0\0")?;
    let little = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let short = |at: usize| -> Option<u16> {
        let bytes: [u8; 2] = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(bytes) } else { u16::from_be_bytes(bytes) })
    };
    let long = |at: usize| -> Option<u32> {
        let bytes: [u8; 4] = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) })
    };
    if short(2)? != 42 {
        return None;
    }
    let directory = usize::try_from(long(4)?).ok()?;
    let entries = usize::from(short(directory)?);
    for index in 0..entries {
        let at = directory.checked_add(2)?.checked_add(index.checked_mul(12)?)?;
        if short(at)? == 0x0112 && short(at.checked_add(2)?)? == 3 {
            return short(at.checked_add(8)?).filter(|value| (2..=8).contains(value));
        }
    }
    None
}

fn orientation_segment(value: u16) -> Vec<u8> {
    let mut out = vec![0xFF, 0xE1, 0x00, 0x22];
    out.extend_from_slice(b"Exif\0\0MM\0\x2A\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01");
    out.extend_from_slice(&value.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    out
}

fn kept_jpeg_segment(marker: u8, payload: &[u8]) -> bool {
    match marker {
        0xE0 => payload.starts_with(b"JFIF\0"),
        0xE2 => payload.starts_with(b"ICC_PROFILE\0"),
        0xEE => payload.starts_with(b"Adobe"),
        0xE1..=0xEF | 0xFE => false,
        _ => true,
    }
}

fn clean_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    let mut turned = None;
    let mut kept = Vec::with_capacity(data.len());
    let mut at = 2usize;
    loop {
        if *data.get(at)? != 0xFF {
            return None;
        }
        let marker = *data.get(at.checked_add(1)?)?;
        match marker {
            0xFF => {
                at = at.checked_add(1)?;
                continue;
            }
            0xD9 => break,
            0x01 | 0xD0..=0xD7 => {
                kept.extend_from_slice(data.get(at..at.checked_add(2)?)?);
                at = at.checked_add(2)?;
                continue;
            }
            _ => {}
        }
        let length = usize::from(be16(data, at.checked_add(2)?)?);
        if length < 2 {
            return None;
        }
        let end = at.checked_add(2)?.checked_add(length)?;
        let payload = data.get(at.checked_add(4)?..end)?;
        if marker == 0xE1 && turned.is_none() {
            turned = orientation(payload);
        }
        if kept_jpeg_segment(marker, payload) {
            kept.extend_from_slice(data.get(at..end)?);
        }
        at = end;
        if marker != 0xDA {
            continue;
        }
        loop {
            let byte = *data.get(at)?;
            if byte != 0xFF {
                kept.push(byte);
                at = at.checked_add(1)?;
                continue;
            }
            match *data.get(at.checked_add(1)?)? {
                0x00 | 0xD0..=0xD7 => {
                    kept.extend_from_slice(data.get(at..at.checked_add(2)?)?);
                    at = at.checked_add(2)?;
                }
                0xFF => {
                    kept.push(0xFF);
                    at = at.checked_add(1)?;
                }
                _ => break,
            }
        }
    }
    let mut out = Vec::with_capacity(kept.len().saturating_add(40));
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut body = kept.as_slice();
    if body.starts_with(&[0xFF, 0xE0]) {
        let (jfif, rest) = body.split_at_checked(usize::from(be16(body, 2)?).checked_add(2)?)?;
        out.extend_from_slice(jfif);
        body = rest;
    }
    if let Some(value) = turned {
        out.extend_from_slice(&orientation_segment(value));
    }
    out.extend_from_slice(body);
    out.extend_from_slice(&[0xFF, 0xD9]);
    Some(out)
}

fn clean_png(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(data.get(..PNG_START.len())?);
    let mut at = PNG_START.len();
    loop {
        let length = usize::try_from(be32(data, at)?).ok()?;
        let kind: &[u8; 4] = data.get(at.checked_add(4)?..at.checked_add(8)?)?.try_into().ok()?;
        let end = at.checked_add(12)?.checked_add(length)?;
        let chunk = data.get(at..end)?;
        if PNG_KEPT.contains(&kind) {
            out.extend_from_slice(chunk);
        }
        if kind == b"IEND" {
            return Some(out);
        }
        at = end;
    }
}

fn clean_webp(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(data.get(..12)?);
    let mut at = 12usize;
    while at < data.len() {
        let kind = data.get(at..at.checked_add(4)?)?;
        let length_bytes: [u8; 4] = data.get(at.checked_add(4)?..at.checked_add(8)?)?.try_into().ok()?;
        let length = usize::try_from(u32::from_le_bytes(length_bytes)).ok()?;
        let padded = length.checked_add(length % 2)?;
        let end = at.checked_add(8)?.checked_add(padded)?.min(data.len());
        let chunk = data.get(at..end)?;
        if kind != b"EXIF" && kind != b"XMP " {
            let start = out.len();
            out.extend_from_slice(chunk);
            if kind == b"VP8X"
                && let Some(flags) = out.get_mut(start.checked_add(8)?)
            {
                *flags &= !0x0C;
            }
        }
        at = end;
    }
    let size = u32::try_from(out.len().checked_sub(8)?).ok()?;
    out.get_mut(4..8)?.copy_from_slice(&size.to_le_bytes());
    Some(out)
}

#[derive(Clone, Copy)]
struct BoxAt {
    kind: [u8; 4],
    start: usize,
    body: usize,
    end: usize,
}

fn box_at(data: &[u8], at: usize, limit: usize) -> Option<BoxAt> {
    let size = u64::from(be32(data, at)?);
    let kind: [u8; 4] = data.get(at.checked_add(4)?..at.checked_add(8)?)?.try_into().ok()?;
    let (size, header) = match size {
        0 => (u64::try_from(limit.checked_sub(at)?).ok()?, 8usize),
        1 => (be64(data, at.checked_add(8)?)?, 16usize),
        size => (size, 8usize),
    };
    let end = at.checked_add(usize::try_from(size).ok()?)?;
    let body = at.checked_add(header)?;
    (body <= end && end <= limit).then_some(BoxAt { kind, start: at, body, end })
}

fn boxes(data: &[u8], from: usize, limit: usize) -> Vec<BoxAt> {
    let mut found = Vec::new();
    let mut at = from;
    while at < limit {
        let Some(next) = box_at(data, at, limit) else { break };
        if next.end <= at {
            break;
        }
        at = next.end;
        found.push(next);
    }
    found
}

fn blank(data: &mut [u8], from: usize, to: usize) {
    if let Some(range) = data.get_mut(from..to) {
        range.fill(0);
    }
}

fn free(data: &mut [u8], found: BoxAt) {
    if let Some(kind) = found.start.checked_add(4).and_then(|at| data.get_mut(at..at.saturating_add(4))) {
        kind.copy_from_slice(b"free");
    }
    blank(data, found.body, found.end);
}

fn blank_times(data: &mut [u8], found: BoxAt) {
    let Some(version) = data.get(found.body).copied() else { return };
    let from = found.body.saturating_add(4);
    let length = if version == 1 { 16 } else { 8 };
    let to = from.saturating_add(length).min(found.end);
    blank(data, from, to);
}

fn clean_boxes(data: &mut [u8]) {
    let limit = data.len();
    for found in boxes(data, 0, limit) {
        match &found.kind {
            b"moov" | b"moof" => clean_movie(data, found, 0),
            b"uuid" => free(data, found),
            b"meta" => clean_items(data, found),
            _ => {}
        }
    }
}

fn clean_movie(data: &mut [u8], parent: BoxAt, depth: u8) {
    if depth > MAX_BOX_DEPTH {
        return;
    }
    for found in boxes(data, parent.body, parent.end) {
        match &found.kind {
            b"udta" | b"meta" | b"uuid" => free(data, found),
            b"mvhd" | b"tkhd" | b"mdhd" => blank_times(data, found),
            kind if BOX_PARENTS.contains(&kind) => clean_movie(data, found, depth.saturating_add(1)),
            _ => {}
        }
    }
}

fn private_items(data: &[u8], info: BoxAt) -> Option<Vec<u32>> {
    let version = *data.get(info.body)?;
    let first = info.body.checked_add(if version == 0 { 6 } else { 8 })?;
    let mut ids = Vec::new();
    for entry in boxes(data, first, info.end) {
        if &entry.kind != b"infe" {
            continue;
        }
        let entry_version = *data.get(entry.body)?;
        let at = entry.body.checked_add(4)?;
        let (id, kind_at) = match entry_version {
            2 => (u32::from(be16(data, at)?), at.checked_add(4)?),
            3 => (be32(data, at)?, at.checked_add(6)?),
            _ => continue,
        };
        let kind = data.get(kind_at..kind_at.checked_add(4)?)?;
        if kind == b"Exif" || kind == b"mime" {
            ids.push(id);
        }
    }
    Some(ids)
}

fn item_extents(data: &[u8], locations: BoxAt, wanted: &[u32]) -> Option<Vec<(usize, usize)>> {
    let version = *data.get(locations.body)?;
    let sizes = be16(data, locations.body.checked_add(4)?)?;
    let offset_size = usize::from((sizes >> 12) & 0xF);
    let length_size = usize::from((sizes >> 8) & 0xF);
    let base_size = usize::from((sizes >> 4) & 0xF);
    let index_size = if version == 0 { 0 } else { usize::from(sizes & 0xF) };
    let mut at = locations.body.checked_add(6)?;
    let count = if version < 2 {
        let count = u32::from(be16(data, at)?);
        at = at.checked_add(2)?;
        count
    } else {
        let count = be32(data, at)?;
        at = at.checked_add(4)?;
        count
    };
    let mut found = Vec::new();
    for _ in 0..count {
        let id = if version < 2 {
            let id = u32::from(be16(data, at)?);
            at = at.checked_add(2)?;
            id
        } else {
            let id = be32(data, at)?;
            at = at.checked_add(4)?;
            id
        };
        let mut in_file = true;
        if version >= 1 {
            in_file = be16(data, at)? & 0xF == 0;
            at = at.checked_add(2)?;
        }
        at = at.checked_add(2)?;
        let base = sized(data, at, base_size)?;
        at = at.checked_add(base_size)?;
        let extents = be16(data, at)?;
        at = at.checked_add(2)?;
        for _ in 0..extents {
            at = at.checked_add(index_size)?;
            let offset = sized(data, at, offset_size)?;
            at = at.checked_add(offset_size)?;
            let length = sized(data, at, length_size)?;
            at = at.checked_add(length_size)?;
            if in_file && wanted.contains(&id) {
                let from = usize::try_from(base.checked_add(offset)?).ok()?;
                let to = from.checked_add(usize::try_from(length).ok()?)?;
                found.push((from, to));
            }
        }
    }
    Some(found)
}

fn clean_items(data: &mut [u8], meta: BoxAt) {
    let inside = boxes(data, meta.body.saturating_add(4), meta.end);
    let Some(info) = inside.iter().find(|b| &b.kind == b"iinf").copied() else { return };
    let Some(locations) = inside.iter().find(|b| &b.kind == b"iloc").copied() else { return };
    let Some(ids) = private_items(data, info) else { return };
    let Some(extents) = item_extents(data, locations, &ids) else { return };
    for (from, to) in extents {
        if from >= meta.end || to <= meta.start {
            blank(data, from, to);
        }
    }
}

pub fn is_plain_picture(data: &[u8]) -> bool {
    data.starts_with(&JPEG_START)
        || data.starts_with(PNG_START)
        || data.starts_with(b"GIF87a")
        || data.starts_with(b"GIF89a")
        || (data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP".as_slice()))
}

// ---- Tests ----
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]
mod tests {
    use super::*;

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, marker];
        out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn exif(orientation: u16, little: bool) -> Vec<u8> {
        let mut out = b"Exif\0\0".to_vec();
        if little {
            out.extend_from_slice(b"II\x2A\0\x08\0\0\0\x02\0");
            out.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0]);
            out.extend_from_slice(&orientation.to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&[0x25, 0x88, 4, 0, 1, 0, 0, 0, 38, 0, 0, 0]);
        } else {
            out.extend_from_slice(b"MM\0\x2A\0\0\0\x08\0\x02");
            out.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1]);
            out.extend_from_slice(&orientation.to_be_bytes());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&[0x88, 0x25, 0, 4, 0, 0, 0, 1, 0, 0, 0, 38]);
        }
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(b"GPS-SECRET-PLACE");
        out
    }

    fn jpeg(orientation: u16, little: bool) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        out.extend(segment(0xE0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0"));
        out.extend(segment(0xE1, &exif(orientation, little)));
        out.extend(segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>SECRET-XMP</x:xmpmeta>"));
        out.extend(segment(0xED, b"Photoshop 3.0\0SECRET-IPTC"));
        out.extend(segment(0xFE, b"SECRET-COMMENT"));
        out.extend(segment(0xE2, b"ICC_PROFILE\0\x01\x01profile"));
        out.extend(segment(0xE2, b"MPF\0SECRET-MPF"));
        out.extend(segment(0xDB, &[1; 65]));
        out.extend(segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]));
        out.extend(segment(0xDA, &[1, 1, 0, 0, 63, 0]));
        out.extend_from_slice(&[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56]);
        out.extend(segment(0xDA, &[1, 1, 0, 0, 63, 0]));
        out.extend_from_slice(&[0x78, 0x9A]);
        out.extend_from_slice(&[0xFF, 0xD9]);
        out.extend_from_slice(b"SECRET-TRAILER");
        out
    }

    fn has(data: &[u8], needle: &[u8]) -> bool {
        data.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn a_photo_loses_its_location_and_keeps_its_picture_and_which_way_up_it_is() {
        for little in [false, true] {
            let mut data = jpeg(6, little);
            clean(&mut data);
            assert!(!has(&data, b"SECRET"), "{}", String::from_utf8_lossy(&data));
            assert!(has(&data, b"JFIF\0"));
            assert!(has(&data, b"ICC_PROFILE\0\x01\x01profile"));
            assert!(has(&data, &[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56]));
            assert!(has(&data, &[0x78, 0x9A, 0xFF, 0xD9]));
            assert!(data.ends_with(&[0xFF, 0xD9]));
            let kept = segment(0xE1, &[]);
            let at = data.windows(2).position(|w| w == &kept[..2]).unwrap();
            assert_eq!(orientation(&data[at + 4..at + 36]), Some(6));
            let once = data.clone();
            clean(&mut data);
            assert_eq!(data, once);
        }
        let mut upright = jpeg(1, false);
        clean(&mut upright);
        assert!(!has(&upright, b"Exif"));
    }

    #[test]
    fn a_broken_photo_is_left_as_it_is() {
        let mut data = jpeg(6, false);
        data.truncate(40);
        let before = data.clone();
        clean(&mut data);
        assert_eq!(data, before);
    }

    fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&[0xAA; 4]);
        out
    }

    #[test]
    fn a_png_keeps_only_what_draws_it() {
        let mut data = PNG_START.to_vec();
        data.extend(chunk(b"IHDR", &[0; 13]));
        data.extend(chunk(b"tEXt", b"Author\0SECRET"));
        data.extend(chunk(b"eXIf", b"SECRET"));
        data.extend(chunk(b"tIME", &[7; 7]));
        data.extend(chunk(b"IDAT", b"pixels"));
        data.extend(chunk(b"IEND", b""));
        data.extend_from_slice(b"SECRET-TRAILER");
        clean(&mut data);
        assert!(!has(&data, b"SECRET"));
        assert!(!has(&data, b"tIME"));
        assert!(has(&data, b"pixels"));
        assert!(has(&data, b"IHDR") && has(&data, b"IEND"));
    }

    #[test]
    fn a_webp_loses_its_metadata_chunks() {
        let riff = |kind: &[u8; 4], body: &[u8]| {
            let mut out = kind.to_vec();
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(body);
            if body.len() % 2 == 1 {
                out.push(0);
            }
            out
        };
        let mut body = b"WEBP".to_vec();
        body.extend(riff(b"VP8X", &[0x0C | 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        body.extend(riff(b"VP8 ", b"pixel"));
        body.extend(riff(b"EXIF", b"SECRET-EXIF"));
        body.extend(riff(b"XMP ", b"SECRET-XMP"));
        let mut data = b"RIFF".to_vec();
        data.extend_from_slice(&(body.len() as u32).to_le_bytes());
        data.extend(body);
        clean(&mut data);
        assert!(!has(&data, b"SECRET"));
        assert!(has(&data, b"pixel"));
        assert_eq!(u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize, data.len() - 8);
        assert_eq!(data[20], 0x10);
    }

    fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn a_video_loses_its_place_and_dates_without_moving_a_byte() {
        let mut header = vec![0, 0, 0, 0];
        header.extend_from_slice(&[0x11; 8]);
        header.extend_from_slice(&[0, 0, 0x03, 0xE8, 0, 0, 0x10, 0]);
        let mut track = atom(b"tkhd", &header);
        track.extend(atom(b"udta", b"SECRET-TRACK-NOTE"));
        track.extend(atom(b"mdia", &atom(b"mdhd", &header)));
        let mut movie = atom(b"mvhd", &header);
        movie.extend(atom(b"trak", &track));
        movie.extend(atom(b"udta", &atom(b"\xA9xyz", b"SECRET+52.5200+013.4050/")));
        movie.extend(atom(b"meta", b"\0\0\0\0SECRET-KEYS"));
        let mut data = atom(b"ftyp", b"isom\0\0\x02\0isomiso2mp41");
        data.extend(atom(b"mdat", b"frames-stay"));
        data.extend(atom(b"uuid", b"SECRET-XMP-PACKET"));
        data.extend(atom(b"moov", &movie));
        let before = data.clone();
        clean(&mut data);
        assert_eq!(data.len(), before.len());
        assert!(!has(&data, b"SECRET"));
        assert!(!has(&data, &[0x11; 8]));
        assert!(has(&data, b"frames-stay"));
        assert!(has(&data, &[0, 0, 0x03, 0xE8, 0, 0, 0x10, 0]));
        assert!(has(&data, b"mvhd") && has(&data, b"tkhd") && has(&data, b"mdhd"));
        assert!(!has(&data, b"udta"));
    }

    #[test]
    fn a_heif_picture_loses_its_exif_item() {
        let mut entry = vec![2, 0, 0, 0, 0, 7, 0, 0];
        entry.extend_from_slice(b"Exif\0");
        let mut picture = vec![2, 0, 0, 0, 0, 1, 0, 0];
        picture.extend_from_slice(b"hvc1\0");
        let mut info = vec![0, 0, 0, 0, 0, 2];
        info.extend(atom(b"infe", &picture));
        info.extend(atom(b"infe", &entry));
        let build = |exif_at: u32, picture_at: u32| {
            let mut locations = vec![1, 0, 0, 0, 0x44, 0x00, 0, 2];
            locations.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 1]);
            locations.extend_from_slice(&picture_at.to_be_bytes());
            locations.extend_from_slice(&6u32.to_be_bytes());
            locations.extend_from_slice(&[0, 7, 0, 0, 0, 0, 0, 1]);
            locations.extend_from_slice(&exif_at.to_be_bytes());
            locations.extend_from_slice(&11u32.to_be_bytes());
            let mut meta = vec![0, 0, 0, 0];
            meta.extend(atom(b"iinf", &info));
            meta.extend(atom(b"iloc", &locations));
            let mut data = atom(b"ftyp", b"heic\0\0\0\0mif1heic");
            data.extend(atom(b"meta", &meta));
            data
        };
        let start = build(0, 0).len() + 8;
        let mut data = build((start + 6) as u32, start as u32);
        data.extend(atom(b"mdat", b"pixelsSECRET-EXIF"));
        clean(&mut data);
        assert!(!has(&data, b"SECRET"));
        assert!(has(&data, b"pixels"));
        assert!(has(&data, b"iinf") && has(&data, b"iloc"));
    }

    #[test]
    fn other_files_are_not_touched_and_names_say_nothing() {
        let mut data = b"%PDF-1.7 SECRET".to_vec();
        let before = data.clone();
        clean(&mut data);
        assert_eq!(data, before);
        assert_eq!(neutral_name("IMG_20261207_153012.JPG", "image/jpeg"), "image.jpg");
        assert_eq!(neutral_name("PXL_20261207.mp4", "video/mp4"), "video.mp4");
        assert_eq!(neutral_name("holiday", "image/png"), "image");
        assert_eq!(neutral_name("a.tar.gz/../x", "image/png"), "image");
        assert!(wanted(true, "application/octet-stream") && wanted(false, "video/webm"));
        assert!(!wanted(false, "application/pdf"));
        assert!(is_plain_picture(&jpeg(1, false)) && is_plain_picture(PNG_START));
        assert!(!is_plain_picture(b"<svg xmlns=") && !is_plain_picture(b"/* XPM */"));
    }
}

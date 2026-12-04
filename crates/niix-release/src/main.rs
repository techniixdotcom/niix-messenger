//! The release tool: makes the update key, and signs update notices with it.
//!
//! ```text
//! niix-release keygen <secret-key-file>
//! niix-release public-key <secret-key-file>
//! niix-release sign <secret-key-file> <platform> <version> <url> <file> <notes> <notice-out>
//! niix-release verify <public-key> <notice-file>
//! ```

use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;

use ed25519_dalek::SigningKey;
use niix_core::update::{self, Notice};
use sha2::{Digest, Sha256};

fn read_key(path: &str) -> Result<SigningKey, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    update::parse_secret_key(&text).ok_or_else(|| format!("{path} isn't an update key"))
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())
}

fn digest(path: &str) -> Result<([u8; 32], u64), String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(buffer.get(..read).unwrap_or_default());
        size = size.saturating_add(read as u64);
    }
    Ok((hasher.finalize().into(), size))
}

fn run(args: &[String]) -> Result<(), String> {
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or_else(|| USAGE.to_owned());
    match arg(1)? {
        "keygen" => {
            let path = Path::new(arg(2)?);
            let seed: [u8; 32] = niix_core::random::array().map_err(|e| e.to_string())?;
            let key = SigningKey::from_bytes(&seed);
            write_private(path, &format!("{}\n", update::secret_key_text(&key)))?;
            println!("{}", update::public_key_text(&key));
            Ok(())
        }
        "public-key" => {
            println!("{}", update::public_key_text(&read_key(arg(2)?)?));
            Ok(())
        }
        "sign" => {
            let key = read_key(arg(2)?)?;
            let (platform, version, url, file, notes, out) = (arg(3)?, arg(4)?, arg(5)?, arg(6)?, arg(7)?, arg(8)?);
            if [platform, version, url, notes].iter().any(|f| f.contains(['\n', '\r'])) {
                return Err("the platform, version, URL and notes must each be one line".to_owned());
            }
            let code = update::version_code(version).ok_or("the version must be like 1.2.3")?;
            let (sha256, size) = digest(file)?;
            let notice = Notice {
                platform: platform.to_owned(),
                version: version.to_owned(),
                code,
                url: url.to_owned(),
                sha256,
                size,
                notes: notes.to_owned(),
            };
            let text = notice.sign(&key);
            // Checked before it goes anywhere: what is published must read back.
            Notice::verify(&text, &key.verifying_key()).map_err(|e| e.to_string())?;
            std::fs::write(out, text).map_err(|e| format!("{out}: {e}"))
        }
        "verify" => {
            let key = update::decode_public_key(arg(2)?).ok_or("not a public key")?;
            let text = std::fs::read_to_string(arg(3)?).map_err(|e| e.to_string())?;
            let notice = Notice::verify(&text, &key).map_err(|e| e.to_string())?;
            println!(
                "{} {} (code {}), {} bytes, {}",
                notice.platform, notice.version, notice.code, notice.size, notice.url
            );
            Ok(())
        }
        _ => Err(USAGE.to_owned()),
    }
}

const USAGE: &str = "usage:
  niix-release keygen <secret-key-file>
  niix-release public-key <secret-key-file>
  niix-release sign <secret-key-file> <platform> <version> <url> <file> <notes> <notice-out>
  niix-release verify <public-key> <notice-file>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem}");
            ExitCode::FAILURE
        }
    }
}

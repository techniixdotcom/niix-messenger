# Architecture

## Shape

```
crates/niix-core     everything that is the same on every platform   (Rust)
crates/niix-tor      the Tor transport, on Arti                      (Rust)
crates/niix-app      setup, lock and unlock, shared by both apps     (Rust)
crates/niix-linux    the Linux app: GTK 4 / libadwaita               (Rust)
crates/niix-ffi      the core's interface for Android, via UniFFI    (Rust)
android/             screens and system glue                         (Kotlin)
```

The core owns keys, storage, the wire format, Tor and the messaging engine. A platform supplies
only what the operating system alone can: screens, notifications, the microphone, and a *device
secret* from its keystore. Because both apps run the same core, they can't drift apart in
behaviour, and a fix lands on both at once.

Android keeps Kotlin for its screens and system glue because the lock-screen call screen, the
foreground service, notifications and the hardware keystore are Java APIs; a Rust
toolkit would still need that glue and would give up the system keyboard handling and
accessibility.

## Decisions

| Area | Choice | Why |
|---|---|---|
| Tor | Arti (the Tor Project's Rust implementation), embedded | No C code and no separate process; reaches and hosts v3 onion services |
| End-to-end encryption | Signal's `libsignal-protocol` crate, pinned to a release tag | The reference implementation, post-quantum handshake and ratchet included |
| Storage | SQLCipher through `rusqlite`, built from source | Whole-file encryption; `rusqlite` is held at 0.40 because Arti needs the same SQLite binding |
| Keys at rest | Argon2id + platform device secret → XChaCha20-Poly1305-wrapped master key | Files alone are useless; files plus device are useless without the passcode |
| Async | Tokio | What Arti runs on |
| Linux UI | `gtk4` + `libadwaita` crates | Native, no runtime to ship |
| Android bridge | UniFFI | Generates the Kotlin side from the Rust interface |
| `unsafe` | Forbidden in every NiiX crate | Enforced by the workspace lints |

A feasibility build with Arti (onion client and service), `libsignal-protocol` v0.107.0 and
SQLCipher linked into one binary compiles cleanly, so the choices above fit together.

## Stages

1. **Foundation (done).** Randomness, the key vault, the encrypted database and schema, onion
   addresses, framing and padding, the transport interface and an in-memory network for tests.
2. **Identity and sessions (done).** Account creation, the contact code, the Signal handshake and
   ratchet between two devices, safety numbers.
3. **Messaging (done).** Sending and receiving with an outbox that retries, read receipts,
   disappearing messages, contact requests, blocking; the Tor transport on Arti.
4. **Linux app (first version done).** Setting up, the lock screen, the chat list, chats,
   contact requests, adding by code, safety numbers, disappearing messages, blocking, settings,
   passcode, delete everything. Still to come on Linux, with the stages they belong to: themes,
   the tray icon and running in the background, QR codes, and translations.
5. **Android app (first version written, not yet built).** The UniFFI interface and a Kotlin
   shell with the same screens as Linux, a foreground service that keeps the app reachable
   while it is open, and notifications.
6. **Attachments, groups, voice messages, linked devices (done).** Files, pictures and voice
   messages, alone or in groups, on both apps; one account on up to six devices.
7. **Voice calls (done)**, one to one, ringing over the phone's lock screen. Group calls are
   still to come.
8. **Updates and packaging (done).** Signed updates on both platforms, the Flatpak and its
   repository, the APK, the release script.
9. **Look and feel (done).** Six themes, the tray, QR codes, chat menus, and twelve languages.
10. **Parity with the old app (done).** Offline delivery through Nostr relays, receiving while
    locked, call consent and ringing while locked, locking by itself, slowed passcode guessing,
    encrypted backups, the duress passcode, remote wipe, wipe if not used, replies, deleting
    for everyone, search, muting, blurred pictures, profile pictures, the photo viewer,
    starting at boot and at login, and the standby update key. `docs/PARITY.md` checks the old
    app feature by feature.
11. **The rest of the old app (done).** Contact pages and the contact list, unverified marks,
    accepting only contacts, announcing when online, cover traffic, photos taken from the chat
    (videos too on Linux), videos and audio played from memory, the save warning, group pictures, adding a
    group member to the contacts, cropping pictures, the decoy account's chats, replies to
    files, call quality, diagnostics, About, checking for messages, NiiX's own keyboard on
    Android, updates over Tor or not and pre-releases, the Google Play build, the tray's Lock,
    and the scripts for keys, pushing, device tests and Flathub.

Every stage ends with its tests passing, `clippy` clean with warnings denied, and nothing in the
tree that doesn't compile.

## Stage 1 in detail

| Module | What it guarantees | Tested by |
|---|---|---|
| `random` | All randomness comes from the operating system | used by every other test |
| `vault` | Master key recoverable only with the device secret and, if set, the passcode; any changed byte of the vault file is detected; parameters can't be weakened or inflated by editing the file | 6 tests |
| `db` | Nothing readable on disk without the key; wrong key refused; schema only moves forward; a file from a newer version is refused; foreign keys and uniqueness enforced | 4 tests |
| `onion` | Only valid v3 addresses parse; a typo is caught by the checksum; checked against a real address | 3 tests |
| `wire` | Frames are bounded before allocation; payloads pad to a few fixed sizes with exactly one encoding | 4 tests |
| `transport` | The engine can be tested end to end in one process, including devices going offline | 2 tests |

## Stages 2 and 3 in detail

| Module | What it guarantees | Tested by |
|---|---|---|
| `account` | An identity key can't be presented under someone else's address (the onion key signs it); contact codes catch typos | 3 tests |
| `session` | Signal's PQXDH handshake and ratchet, used unmodified; a failed decrypt changes nothing; a changed identity key is refused until the user accepts it; a replayed handshake is refused; safety numbers match on both sides; sessions survive a restart | 10 tests |
| `proto` | Newer versions can add fields and kinds without breaking older ones | 2 tests |
| `engine` | A message is in the outbox until the other device has stored it; order is kept; a duplicate is stored once; a blocked sender can't tell; a lost session is rebuilt without losing the message; read receipts and disappearing messages on both sides | 8 tests |
| `niix-tor` | The onion service comes up at the account's address or not at all; the onion key is never on disk in the clear | 1 test |

## How two devices talk

There is no server. A device that has something for another connects to its onion address and,
on that one connection:

1. If it has no session yet, asks for the other's *pre-key bundle* and starts one (PQXDH). The
   bundle carries the account certificate, so it can only be the bundle of that address. A
   device makes new pre-keys every 7 days and deletes the old ones 30 days later, so a first
   message that was recorded can't be opened with keys taken from the device afterwards.
2. Sends each waiting item as a *delivery*: its own address, the ciphertext, and with a first
   message its certificate.
3. Gets an answer per delivery: **stored** (done), **reset** (start a fresh session and send
   again, once), or **rejected** (it will never be accepted; the message is marked failed).

Nothing counts as sent until the other device says *stored*, which it says only after writing
the message to its database. Until then it stays in the outbox and is retried, 5 seconds
doubling to 15 minutes. So both devices have to be online at the same moment for a message to
move; it waits as long as that takes.

Inside the ciphertext is the *content*: a text, a read receipt, or a timer change. Content is
padded before encryption (512 bytes doubling to 16 KiB, then 16 KiB steps).

## Stage 4 in detail

`niix-app` is the layer both apps share: it turns a data folder and a device secret into a
running engine, and owns the three states an app can be in (new, locked, open). It is tested by
creating, locking, unlocking, changing the passcode, opening the same files with another
device's secret (refused), and wiping (nothing left on disk).

`niix-linux` holds no logic of its own beyond windows. The device secret comes from the desktop
keyring (through the Secret portal inside a Flatpak). Where there is no keyring it is kept in a
file beside the data and Settings says that the passcode is then the only protection. It was
run here under a virtual display: creating an account, adding a contact by code, sending
(queued, since there is no Tor here), restarting and finding everything still there.

Closing the window quits the app. Running in the background with a tray icon comes back with
the rest of the desktop polish.

## Stage 5 in detail

`niix-ffi` exports one object, `Niix`, with plain methods and plain data. UniFFI generates the
Kotlin for it from the compiled library, so the two sides can't disagree about a type. It is
the only crate allowed to contain `unsafe`, and only in generated code.

The Kotlin side is small on purpose: the Keystore-wrapped device secret, a foreground service,
notifications that say only "New message", and the screens. It holds no keys and makes no
decisions about them.

The screens are the old app's own, ported as they were: Android views and Material components,
the same layouts, themes, launcher icons and translations, with the old data layer replaced by
calls into the core. What only the screens need and must be readable before unlocking (the
theme, the keyboard choice, notification privacy, when to look for updates) is kept in an
Android preferences file, as the old app kept it.

The Android tool versions (Android Gradle Plugin 8.13.2, Kotlin 2.2.21, compile SDK 36) are the
ones the old app built with. AndroidX Core 1.18 and later need compile SDK 36.1, so Core is held
at 1.17.0 and the other AndroidX libraries at releases that need no more; moving past that is an
Android Gradle Plugin upgrade to make deliberately, not as a side effect.

## Attachments

A file is encrypted once, with a key of its own (XChaCha20-Poly1305 over 64 KiB chunks, each
chunk's nonce carrying its number and whether it is the last). That ciphertext is what the
sender keeps, what travels, and what the receiver keeps: no attachment is on disk in the clear
on either device, and nothing is encrypted twice.

**Photos and videos say nothing extra.** Before a picture or a video is encrypted, what it
carries besides the picture is removed (`scrub`): the place, the camera and the dates in a
JPEG's EXIF, XMP and comments (only which way up it is stays), a PNG's text and time chunks, a
WebP's EXIF and XMP, and in MP4, MOV and HEIF files the notes, the place, the dates and the
EXIF item, blanked in place so the file still plays. It goes out named `image.jpg` or
`video.mp4`, not under the name the camera gave it. Other files are sent as they are.

The message that carries a file holds its name, type, size, key and the SHA-256 of its
ciphertext, and travels like any message, inside the Signal session. The ciphertext follows on
the same connection, outside the session, since it is already encrypted and its key is not:

1. The sender *offers* it by hash and size.
2. The receiver answers *send from byte N* (so a transfer cut off half-way carries on where it
   stopped), *have it*, or *no*. It says yes only to a ciphertext that a stored message from an
   accepted contact is waiting for, and only up to the size that message implies, so a stranger
   can't fill the disk.
3. The ciphertext goes over in pieces. When the last has arrived, the receiver checks size and
   hash; only then does it become the message's file.

A picture is decrypted into memory to be shown; any file is decrypted to wherever the user
chooses to save it. When a message is deleted, cleared or disappears, its file goes with it.
The limit is 100 MB per file. A file from someone who is still only a request is not taken;
the message says to ask them to send it again.

| Module | What it guarantees | Tested by |
|---|---|---|
| `blob` | Nothing readable on disk; a flipped bit, a missing tail or swapped chunks are caught; a transfer resumes; bytes that don't hash to their name never become a file; unreferenced files are removed | 5 tests |
| `engine` | A file arrives whole and identical; the same file twice travels once; a stranger's file is refused and the sender doesn't retry forever; deleted and expired messages take their files with them; file names and types from the wire are made safe | 4 tests |

## Groups

A group has no server and no shared key. Every member keeps its own copy of the group: sixteen
random bytes naming it, a name, the members' addresses, a revision number, and an admin. A
message written in a group is sealed and delivered to each member separately, over the Signal
session with that member, with the group's id inside: what a member receives in a group is
exactly as private as what it receives alone. Members who don't know each other open sessions
on their own the first time one writes.

Whenever the name or the membership changes, the member who changed it sends the new state, with
the revision one higher, to everyone in the group and to anyone just removed. A device takes an
update only if

- it comes from someone in the group as this device knows it, and the revision is newer;
- people are removed, or the admin changes, only if it comes from the admin;
- for a group this device doesn't know yet, this device is in it. If whoever added it isn't an
  accepted contact, the group is a request: its messages are kept, but no file is fetched until
  the user accepts it.

A message from someone not in the group, for a group this device has left, or claiming a group
that doesn't exist is dropped. Leaving tells every member; if the admin leaves, the role passes
to the remaining member with the lowest address, which every member works out the same way
without asking. Someone met through a group becomes a contact that isn't accepted: they stay out
of the chat list, their name is the one they give themselves, and only this device's own name
goes out with an update, never what the user calls the others.

What the user sees as lines in the chat (made, renamed, added, removed, left) are stored as
messages of their own kind, already read.

Known limits: two members changing the group at the same moment from the same revision leave
the members disagreeing until the next change; someone who joined after this device left can't
add it back, because this device doesn't know they are in the group. There are no read
receipts in groups, and at most 50 people, this device included, since every message goes to
each of them over Tor.

| Module | What it guarantees | Tested by |
|---|---|---|
| `engine` | Messages reach every member, including people who never met; a rename reaches everyone; only the admin removes; the removed can't write and don't receive; leaving and the admin role passing on; a group from a stranger is a request; forged messages, takeovers and goodbyes from outsiders change nothing; blocked members are skipped | 3 tests |

## Voice messages

A voice message is an attachment of its own kind: Ogg Opus, mono, 48 kHz, 24 kbit/s (about
180 KB a minute), at most fifteen minutes, with its length in the message. It travels and is
stored exactly like any other file: encrypted once, never on disk in the clear.

- **Recording.** Both apps hand the microphone's raw sound to the core's `voice` recorder,
  which warps it (below), encodes it to Opus and writes the Ogg file, all in memory: nothing
  touches the disk until it is sealed, on either platform. Linux reads the microphone through
  GStreamer, Android through `AudioRecord`. Android asks for the microphone the first time.
  The Ogg file names no encoder version, only "NiiX".
- **Warping against location by sound.** Faint background sound, such as a passing aircraft,
  can place a recording within about a hundred metres: the aircraft's pitch curve, matched to
  public flight-tracking data, says where the microphone was. The core's `warp` module plays
  the sound back at a speed that drifts at random (slowly, over seconds, with quicker small
  wobbles on top), so every background tone is bent by a curve that is different every time,
  while voices stay clear. Voice messages get the strongest drift (up to 6 percent, up to four
  seconds of internal delay, which nobody waits for); the sound of videos from the Linux
  camera a gentler one, so lips and words stay together; calls one that adds at most a fifth
  of a second of delay. Measured on speech over an aircraft tone, fitting a flyover to a warped
  voice message misjudges the moment of closest approach by most of a second and the spread
  of the pass by about a fifth, on average, and more the fainter the aircraft: it makes the
  location less precise, it doesn't make it impossible, and a good fit is still found now and
  then. A steady hum in the same recording, such as mains electricity, is bent the same way,
  and someone who finds one could measure the warping from it and partly undo it. Silencing
  the pauses between words was tried and measured: the aircraft could be traced as well under
  the speech, so it isn't done. Files sent as files are sent as they are.
- **Playing.** The recording is decrypted into memory and played from there on both platforms.
  On Linux only the Ogg demuxer and the Opus decoder ever see it, never a general-purpose
  decoder that would guess the format, so a file dressed up as a voice message reaches as
  little code as possible. On Android the system player plays it.
- **Checks.** The core refuses to send a voice message that isn't audio or whose length is
  zero or over fifteen minutes; one received like that is shown as an ordinary file.

| Module | What it guarantees | Tested by |
|---|---|---|
| `engine` | A voice message arrives as one with its length; bad ones are refused when sent and shown as plain files when received | 1 test |
| `niix-linux` `voice` | A recording plays to the end and rewinds; something that isn't Ogg Opus doesn't play | 3 tests |
| `voice` | A recording is valid Ogg Opus (checksums, headers, end position), decodes to what was recorded, stops at fifteen minutes; nothing recorded is an error | 4 tests |
| `warp` | A tone is bent but stays within a few percent; a flyover fitted to the warped sound is placed wrongly; delay never passes its ceiling and nothing is lost; rates convert; each recording is bent differently | 5 tests |

The Flatpak (stage 8) needs the PulseAudio socket for the microphone and speakers.

## Linked devices

One account can be used on up to six devices: the one it was made on (the *main* device) and
five *linked* ones. Nothing secret is ever copied between them. Every device has its own onion
address, its own Signal identity and its own sessions; what makes them one account is a signed
list:

- The account's address, the one on its contact code, is the main device's. The main device's
  onion key signs the list of linked devices, with a revision number.
- Each linked device signs the account's address with its own onion key. Without that, an
  account could claim someone else's device, and their messages would look like its own.
- Whoever has the contact code can check everything from it: the code's address checks the
  list, the list names each device, and each device's certificate binds its Signal identity
  to its address. Safety numbers stay the main device's.

**Linking.** The new device shows a link code: its address, its identity key and sixteen
random bytes. The user pastes it into the main device, which pins that key, as for a contact,
and sends the new device its name, contacts and groups with the secret from the code. The new
device takes nothing else while it waits, and nothing at all without the secret. It then
signs its consent and sends it back; the main device adds it to the list and sends the new
list to its other devices and to every accepted contact and group member. Past messages are
not copied. Both devices must be online at the same time.

**Every message goes to every device.** Writing to a contact means writing to each of their
devices: the list says which. Before the first thing sent to someone after this account's list
changed, they are sent the new list. What a device sends, it also sends to the account's other
devices as a copy, files included; reading, contacts, renames, blocking, the name and every
group change are sent along the same way.

**Unlinking** happens on the main device. The device, the account's other devices and its
contacts get a list without it; it stops being able to send, and says so.

Known limits: only the main device can link and unlink, so an account whose main device is
lost can't change its devices any more (the linked ones keep working). Read receipts from
others reach only the device the message was sent from. Deleting everything on the main
device ends the account for its linked devices too.

| Module | What it guarantees | Tested by |
|---|---|---|
| `devices` | A list checks only if signed by its account and endorsed by every device on it; no device twice, the account not on it, at most five; link codes catch typos | 3 tests |
| `engine` | Linking needs the secret; a waiting device takes nothing else; a linked device has the contacts, groups and name and hands out the account's code; contacts write to every device; a device's message reaches the contact as the account's, with a copy for the others; reading, contacts, renames, the name and group changes follow; unlinking stops it sending and contacts stop writing to it | 2 tests |
| `proto` | Every content kind survives encoding (a kind missing from the list of tags would silently read as nothing) | 1 test |

## Calls

One-to-one voice calls, on Linux and Android, between any of the devices of two accounts.

**Starting.** The caller connects straight to every device of the contact (no outbox: a call
is now or never) and sends each a call offer, sealed with the Signal session like a message,
so only that device can read it and only the caller can have sent it. The offer holds a call
id and a fresh 32-byte secret. A device rings only if the offer is from an accepted, unblocked
contact and less than a minute old, and if it isn't already in a call (then it answers
"busy"). The first device to answer gets the call; the others are told it was answered
elsewhere and stop ringing.

**Encryption.** Each direction gets its own key from the secret (HKDF-SHA-256, the call id as
salt), and each connection its own again, from 16 random bytes the caller puts in that
connection's offer, so two devices ringing at once never share a key. Every signal (ringing, answer, sound, ping, hang-up) is encrypted on its own with
XChaCha20-Poly1305, numbered in order, so nothing can be replayed, dropped, reordered or
forged without the call ending. The secret exists only in memory, for the length of the call.

**Sound.** Opus, 48 kHz mono, 24 kbit/s *constant* bitrate, 20 ms frames, two to a packet, a
packet every 40 ms whether anyone speaks or not, muted included, each padded like every other
frame. With a variable bitrate, packet sizes give words away even through encryption; here
the traffic says nothing. Arriving sound waits in a short buffer (200 ms), since Tor's delays
vary; a backlog over a second is skipped so the call stays close to live, and gaps are smoothed
over by Opus briefly, then silent. Over Tor, expect a delay of about half a second to a second
each way.

**Platforms.** Linux records and plays with GStreamer, cancelling echo with WebRTC's canceller
when GStreamer's bad plugins are there. Android uses the system's voice-call path (its echo
cancelling and noise suppression), rings with the phone's ringtone and vibration, shows the
call over the lock screen and turns the screen on, keeps the microphone allowed with the screen
off for the length of the call, and switches between earpiece and speaker. Answering opens the
call screen, since Android allows the microphone only to an app in front. Notifications say
"Incoming call" and "Missed call", never who.

Every call leaves a line in the chat: outgoing or incoming with its length, missed, declined.

**Consent.** Calls are off with everyone until the user turns them on for a contact, and only a
verified contact can have them turned on. Each device tells each of the contact's devices, in a
`CallPermission` inside the Signal session, with a *ring key* for that pair (HMAC of a random
ring root kept in the database and the contact's address). The rule that matters is the
callee's: an offer from someone not allowed, or not verified, is answered "not permitted" before
anything rings. Unverifying, blocking or accepting a changed safety number turns calls off and
ends a call in progress.

**The code.** Both screens show eight digits from HKDF of the call's secret and id. They match
only if nobody stands between the two devices.

**Ringing while locked.** A locked device can't read an offer. The caller sends it a token:
time, 16 random bytes, and an HMAC with the ring key over both and the device's address. The
locked service (below) rings if the time is within two minutes, the nonce is new and the MAC
matches one of its keys, and shows only that a call is coming in. The caller tries the offer
again every three seconds while it rings; unlocking to answer starts the engine, the offer comes
through, and it is answered without a second tap. A stolen ring key can make one device ring
while calls are allowed with its owner, and nothing else.

Known limits: one call at a time; group calls are not built yet. There is no server to wake a
device: a phone rings only while NiiX runs, open or locked.

| Module | What it guarantees | Tested by |
|---|---|---|
| `call` | Each side opens only the other's signals; replays, forgeries and another call's keys fail; frames are all the same size; sound comes through after the buffer; a backlog is skipped, a dry spell smoothed then silent | 3 tests |
| `engine` | A call rings, connects, carries sound both ways, mutes, and ends on both sides with a line in each chat; declined, busy and unreachable end as such; every device rings and the first to answer takes it while the others stop; someone not accepted never rings | 3 tests |
| `niix-linux` `call_audio` | The recording and playing pipelines are well formed, with and without echo cancelling | 1 test |

## Offline delivery

When a contact's device can't be reached, what is sent waits for it on public Nostr relays,
sealed: the same Signal-encrypted delivery, sealed again with AES-256-GCM under a key from a
mailbox secret that only the two devices share, and posted under a tag (a hash of the secret, the
week and one of 1024 buckets) that changes every week. The relays see neither who it is from nor
who it is for, and each event is signed with a fresh key. Each device listens on its mailboxes
plus decoy tags, padding the list to a multiple of sixteen. Connections to relays go over Tor,
with a separate circuit each; `ws://` is allowed only to onion relays. Posting starts five
seconds after a direct attempt goes unanswered, and the same item is posted again at most every
twelve hours. Events expire after fourteen days (NIP-40). It can be turned off, and the relays
changed, in the settings.

## Receiving while locked

With a passcode, the database (and so the Signal sessions) is closed while locked. So that
messages still arrive, a small *locked state* is kept outside it: the onion key, the mailboxes
and relays, and the ring keys, sealed with XChaCha20-Poly1305 under a key from the device
secret (the keystore, the keyring), not the passcode. While locked, a service with its own Tor
holds the device's address: it accepts deliveries and acknowledges them as stored, takes mailbox
envelopes from the relays, and rings for calls; files, new sessions and call offers wait until
unlocking. What arrives goes, still Signal-encrypted and sealed again, into an append-only inbox,
which unlocking takes in as if it had just arrived, then deletes. Nothing in the locked state
can read a message. "Disconnect when locked" deletes it and keeps the device off the network
while locked. On Android the connection service keeps running while locked, and starts again
after the phone restarts or NiiX is updated.

## Locking and passcodes

With a passcode, NiiX locks by itself: on a phone a minute after it leaves the screen, on a
desktop when the window goes to the tray or after five minutes without use; never during a call.
After four wrong passcodes, each try waits: 30 seconds, then a minute, two, five, fifteen, and an
hour from the tenth on. The count and time are kept beside the vault and checked against the
wall clock and the time since the device started, which can't be set; a wall clock set back
counts as no time having passed.

## Emergencies

**Duress passcode.** A second passcode that, entered instead of the real one, erases everything
and opens a new account under a chosen name, protected by that passcode. Its file always
exists, holding a random passcode when none is set, so its presence says nothing.

**What a wipe does.** The key files are overwritten with random bytes before they are deleted,
and on Android the device key in the hardware keystore is destroyed and a new one made, so
what was wrapped with the old one can't be opened even if a deleted file is recovered.

**Remote wipe.** The user can let chosen contacts erase this device; they are told with a
`WipeNomination` and can then send a `Wipe`, honoured only from them, over the Signal session.
Nothing is sent back. A wipe from another device of the same account is always honoured, so
erasing one device can erase the others: it waits up to fifteen seconds for the request to
reach them.

**Wipe if not used.** If NiiX hasn't been open for a chosen time (3 hours to 7 days), it erases
everything: checked on start, every minute while it runs locked, and before unlocking.

**The decoy account.** After a duress wipe, the new account gets a few short, ordinary chats
with made-up contacts at random onion addresses, dated in the past and in the person's language,
so it doesn't look freshly made. The contacts don't exist: nothing is ever sent to them.

## Privacy settings

**Only contacts.** With "Only accept messages from known contacts" on, anything from someone not
added (or met in a group you are in) is dropped before it is stored.

**Announcing when online.** Off by default. When on, coming back online sends each contact an
`Online` message, at most every ten minutes; their devices then try what was waiting for you at
once instead of at the next retry. These, like cover messages, go in the outbox as *transient*:
never handed to a relay, and dropped after five minutes.

**Cover traffic.** When on, a `Cover` message of random padding (up to 900 bytes) goes to a
random contact every 20 to 180 seconds. It looks like any other message on the wire, and the
other side drops it unread.

**NiiX's own keyboard (Android).** As in the old app, it is a panel docked along the bottom of
the screen, for the message field, the New message fields and renaming. With it on, the phone's
keyboard is never started for those fields; every other field (the passcode among them) uses the
phone's keyboard, asked not to learn from what is typed (`IME_FLAG_NO_PERSONALIZED_LEARNING`).
Languages that need composition a key grid can't do use the phone's keyboard.

**Diagnostics.** The core keeps the last 400 lines of what it did (connections, relays, calls),
in memory only, with no message content or names; locking erases them.

## Photos, videos and playing files

On Linux NiiX takes photos and videos itself, so nothing passes through a camera app or lands
in a gallery: GStreamer records VP8 and Opus into WebM in the data folder's `capture`
(owner-only), the camera coming through the camera portal in the Flatpak, and the sound is
warped on its way in (see Voice messages). The file is encrypted into the attachment store as
it is sent, then deleted, and the folder is emptied at every start in case NiiX stopped
midway. A photo on Linux never touches the disk: it is a frame from the preview, encoded in
memory. On Android, photos are taken by the system camera, which writes straight into NiiX's
private temporary folder through its file provider, never into the gallery; a half-written
photo from a cancelled shot is deleted. Android takes no videos in the app; a video picked
from the device is sent as it is.

Received videos and audio files play from memory (Android's `MediaDataSource`, GTK's
`MediaFile` over a memory stream); the decrypted bytes are never written out. Saving a file
first warns that the copy will be an ordinary, unprotected file.

## Backups

A backup holds the database and the attachment files, encrypted with a passphrase of at least
twelve characters stretched with Argon2id, in 64 KiB chunks of XChaCha20-Poly1305 whose last is
marked, so a file cut short is refused. The database travels exported under a random key that
travels inside too. Restoring unpacks into a folder of its own and checks everything before it
takes the place of anything, and the restored database is exported again under this device's
key. Tor's state and the preferences are not in it.

## Updates

Both apps tell the user about a new version, each in the way its platform trusts.

**Android.** The release script signs a short text *notice* with the update key, an Ed25519 key
kept by whoever releases: platform, version, version code, the APK's address, its SHA-256 and
size, and a line of notes. The notice goes into every GitHub release, so the latest release
always has one. The public key and the notice's address are compiled into the APK
(`NIIX_UPDATE_KEY`, `NIIX_UPDATE_URL`); an APK built without them never looks. So is the
public half of a *standby* key (`NIIX_UPDATE_STANDBY_KEY`), whose secret half is kept offline,
apart from the update key: a notice signed with either is accepted, so losing the update key
doesn't strand every installed app.

- The app fetches the notice over Tor, on a circuit of its own, from GitHub only (`github.com`
  and the two hosts its downloads redirect to), with TLS checked against the Mozilla roots.
  Nothing about the device is sent; GitHub sees a Tor exit asking for a public file.
- It checks once a day, and when asked in Settings. A notice with a bad signature, for another
  platform, or not newer than what is running is ignored.
- A newer version is announced in a dialog with its notes and size, at most once a day for the
  same version: **Download** opens the APK's address from the notice in the browser, **Copy
  link** copies it (to open in Tor Browser, which keeps the download private).
- NiiX doesn't download or install anything itself, and has no permission to install apps
  (`REQUEST_INSTALL_PACKAGES` is removed from the manifest even if a library asks for it): an
  app that installs its own updates is the kind Play Protect flags as potentially harmful. The
  person opens the downloaded APK, and Android installs it over NiiX only if it is signed with
  the same key as the app already installed. Downloads left behind by earlier versions, which
  installed updates themselves, are deleted.

**Pre-releases.** With "Include pre-releases" on, the app also reads the notice published by
`./BUILD.sh --prerelease` to a release of its own (`prerelease-channel`), whose address is
compiled in as `NIIX_UPDATE_PRE_URL`, and offers whichever is newer. Turning it off never goes
back to an older version.

**Over Tor or not.** "Update over Tor" is on by default. Off, the notice is fetched over a
normal TLS connection to the same GitHub hosts; it is checked the same way. The download itself
goes through whatever browser the person opens it in.

**Google Play.** The `play` flavor doesn't look for new versions at all; Google Play updates
it.

**Linux.** The Flatpak updates from its own repository, signed with GPG, like any Flatpak. The
app watches for a new version through the Flatpak portal, shows a banner, installs it through
the portal when asked, and restarts into it. Outside the Flatpak (a build from source) it
leaves updating to whoever built it.

| Test | Checks |
|---|---|
| `update::tests` | a signed notice reads back; any change to it fails the signature; version codes |
| `niix-release` (by hand) | key made with owner-only permissions and never overwritten; a notice signs and verifies; multi-line fields refused |

## Look and feel

**Themes.** Six: Pink, Green, Orange and Royal blue (black, each with its colour), Light, and
Dark (dark grey). Their colours are defined once, in `niix-app` (`prefs.rs`), and both apps draw
from them: Linux turns them into libadwaita's named colours, Android into a full Material colour
scheme, every role set so nothing falls back to Material's purple. A test checks that every
text colour reads at 4.5 to 1 or better against what it is drawn on.

**Preferences** (the theme, and whether NiiX stays in the tray) are kept in a small plain file,
`prefs`, beside the vault rather than in the encrypted database: the lock screen needs the theme
before anything is unlocked, and nothing in it is private. It is replaced in one step, so a
crash leaves the old one; a damaged file reads as the defaults. Deleting everything deletes it.

**The tray (Linux).** A StatusNotifierItem through `ksni`: click to show or hide the window; its
menu has Open and Quit; its tooltip counts unread messages. Closing the window, or minimising it
where the desktop says so (X11 does, Wayland doesn't tell apps), leaves NiiX running in the tray,
unless turned off in Settings. Where there is no tray, closing quits as before: NiiX is never left
running with no way back to it, and if the tray goes away while the window is hidden, the window
comes back. Quit, from the tray or Ctrl+Q, closes NiiX properly. While it runs in the tray its
keys stay in memory, as they must for messages to arrive; quitting is what clears them.

**QR codes.** Made in the core (`qr.rs`, medium error correction), so both apps show the same
code: the contact code under My contact code, and the link code on a new device's waiting
screen. Always dark on white with the standard margin, whatever the theme. The phone scans them
with the camera (CameraX) and reads them with ZXing, on the phone; a scanned code is only
accepted if it is the kind expected (`niix:` or `niix-link:`), and fills the field rather than
acting by itself.

**Chat menus.** A chat's menu is on its row in the list too: right-click, a long press on a touch
screen or the Menu key on Linux, a long press on Android. It is the same menu as in the open chat,
and does the same things.

| Test | Checks |
|---|---|
| `prefs::tests` | every theme's contrast; theme names round-trip; preferences save and load; a damaged file gives the defaults |
| `qr::tests` | codes are square, the right size, with finder patterns; empty and too-long text refused |
| `style::tests` (Linux) | every theme makes well-formed CSS |
| By hand, under Xvfb | each theme; a contact code on screen read back by ZXing; the row menu; the tray icon with a stand-in tray: close to tray, click to show, Quit from its menu |

## Languages

English, German, French, Spanish, Italian, Russian, Persian, Chinese, Arabic, Japanese, Thai and
Korean, on both apps, from one set of catalogs in the core (`niix-app`, `i18n.rs` and
`locales/*.json`).

- Text is written in English in the code, inside `tr("…")`, `trf("…", …)` with `{placeholders}`,
  or `trn("…", "…", count)` for counts. The English is the key; a catalog maps it to its
  translation. Anything a catalog lacks shows in English, so a gap never breaks a screen.
- Counts use each language's plural rules (CLDR): one form in Chinese, Japanese, Korean and
  Thai, three in Russian, six in Arabic.
- The language follows the system, or the one chosen in Settings (kept with the theme, so the
  lock screen has it too). Android's per-app language setting is offered as well. Arabic and
  Persian lay the windows out right to left.
- Errors from the core are shown as sentences of their own, in the language (`messages.rs`),
  never as the core's own English.
- A test reads both apps' source code, finds every text, and fails if any catalog lacks one,
  has one no longer used, or has different `{placeholders}` or a missing plural form. Adding a
  text means adding it to all eleven catalogs; the test says which.

| Test | Checks |
|---|---|
| `i18n::tests` | every catalog parses; every text in both apps is in every catalog with the same placeholders and every plural form; plural rules; choosing a language |
| `messages::tests` | every reason the core gives for refusing has its own sentence |
| By hand, under Xvfb | the Linux app in Arabic (right to left), Japanese, German and Russian |

## Not verified yet

- **Tor on the real network.** `niix-tor` compiles and its start-up is tested, but no message
  has crossed Tor: the machine this was written on can't reach the network. Its first real use
  will be the first test of connecting, hosting and reconnecting.
- **Arti's experimental parts.** Handing Arti our own onion key and keeping keys in memory only
  use two Arti features it marks experimental (`experimental-api`, `ephemeral-keystore`).
- **A real call.** Calls were tested end to end between devices on the in-memory network, sound
  included; never over Tor, never with a real microphone and speakers, and never on a phone.
- **A real microphone.** Recording was tried with GStreamer's test tone standing in for a
  microphone, and with no microphone at all (it says so); playing was tried with a silent
  output. Neither app has recorded a voice or played one aloud yet.
- **The tray on a real desktop.** It was tried against a stand-in tray, not KDE or GNOME's
  AppIndicator extension, and not inside the Flatpak.
- **Scanning with a phone's camera.** The decoding was tried on screenshots, on a computer, the
  way the phone feeds camera frames to it; the camera itself has never run.
- **Taking photos and videos.** The Linux camera code was built and its pipeline descriptions
  are standard GStreamer, but this machine has no camera, so it has not recorded anything; the
  Android camera screen was checked for syntax only. Neither has played a received video aloud.
- **NiiX's own keyboard** was checked for syntax only, like the rest of the Kotlin.
- **`BUILD.sh`** passes `shellcheck`; making, showing and backing up the keys, the menu, the
  reviewer's archive, setting the version and reading Google's package list were run here. The
  downloads (rustup, Java, the Android SDK, the GitHub CLI) and the distribution packages could
  not be, because this machine can't reach those sites: the first run on a real machine is
  their first test, and none of the options has made a real release yet.
- **The translations** were written without a native speaker of each language checking them.
  They are careful and consistent, but a review by people who speak them is still worth having.
- **The keyring.** The machine this was written on has none, so only the file fallback has run.
- **Real Nostr relays, and receiving while locked over Tor.** Offline delivery, receiving while
  locked and ringing while locked were tested end to end on the in-memory network and relays;
  never against a real relay or over Tor.
- **Starting at login.** The autostart entry is written as the specification says (tested); the
  Background portal path, in a Flatpak, has not run.
- **The Android-only parts added for parity** (the boot receiver, auto-lock, the locked-call
  notification, the battery notice, the screenshot switch, the picture picker) were checked for
  syntax only, like the rest of the Kotlin.
- **The Flatpak.** The manifest parses and its desktop file and metadata validate, but it has
  never been built: the machine this was written on can't reach Flathub. Nor has the release
  script published anything, nor has an update been installed on either platform.
- **Android.** The Rust interface compiles and its Kotlin bindings generate, on Linux. Nothing
  has been cross-compiled for Android, and the Kotlin app has never been compiled: it was
  checked for syntax only. Expect the first build to turn up errors.

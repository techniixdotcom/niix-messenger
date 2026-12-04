# The old app, feature by feature

Every feature of the old Kotlin app (version 1.0.1 and its unreleased changes), checked against
the new Rust app. Taken from the old app's README, `docs/HOW-IT-WORKS.md`, its settings and
string resources, and its source.

- **Done**: the new app has it.
- **Different**: the new app does the same job another way, on purpose.

The last column was the priority while features were still being carried over; every row is now
done, so it is empty.

## Summary

Every feature of the old app is in the new one, on Android and on Linux where it applies:
offline delivery through Nostr relays, receiving while locked, calls only between people who
allowed them (with the eight-digit code, ringing while locked, and a note when Tor is slow),
locking by itself and slowing down passcode guessing, encrypted backups, the duress passcode with
a decoy account, remote wipe, wipe if not used, replies (to files too), deleting for everyone,
search, muting, blurred previews, profile and group pictures with cropping, the photo viewer,
photos taken from the chat (and videos on Linux), videos and audio played from memory, contact pages and the
contact list, unverified marks, cover traffic, announcing when online, accepting only contacts,
NiiX's own keyboard, diagnostics, About, updates over Tor or not and pre-releases, starting at
boot and at login, the standby update key, a Google Play build, and the release scripts.

Three things are done another way on purpose, and are marked Different: groups use one Signal
session per member instead of sender keys, calls are noted in the chat instead of a separate
history, and screenshots are blocked unless allowed.

## Accounts and contacts

| Feature | New app | Priority |
|---|---|---|
| No phone number, email or server; an onion address and Signal keys made on the device | Done | |
| Share your code by QR or copying | Done: QR on both apps; scanning with the phone's camera | |
| Read a QR code from a screenshot or photo, on Linux | Done: "Read the code from a picture" next to the code boxes | |
| Message requests from people you haven't added: accept or block | Done | |
| Safety numbers, and marking a contact verified | Done | |
| "Unverified" shown on requests and chats | Done: "Not verified" under the chat's name and on requests, in both apps | |
| Rename a contact | Done | |
| A contact's profile page | Done: "Contact info": picture, name, address, verified or not, safety number, rename, mute, calls, remote wipe, block, delete | |
| Your name | Done | |
| Profile pictures, with cropping | Done: the square to show is moved and zoomed over the picture, then made small; contacts and your other devices get it | |
| A list of contacts apart from chats, and "new message" to start one | Done: "New message" lists the contacts, searchable (Ctrl+N on Linux) | |

## Messages

| Feature | New app | Priority |
|---|---|---|
| End-to-end encryption with the Signal protocol, post-quantum key agreement (PQXDH) | Done | |
| Signal's post-quantum ratchet (SPQR) on every message | Done: libsignal v0.107 runs SPQR on every session and requires it of both sides | |
| Messages padded to fixed sizes | Done | |
| Disappearing messages, counted from when a message is read | Done | |
| Read receipts, with a setting | Done | |
| Replies to a message (only its id travels) | Done | |
| Copy a message | Done: a Copy action on both, in the message's menu | |
| Delete for me, delete for everyone | Done: for everyone, only your own messages | |
| Search in a chat | Done | |
| Mute a chat | Done | |
| Blurred previews, tap to reveal (on by default) | Done: on by default, with a switch | |
| Delivery marks: waiting, sent, read, not delivered | Done | |
| "Relayed" mark, and "Send again" for a failed message | Done | |
| **Offline delivery through Nostr relays** (sealed, weekly-changing shared labels, decoy labels, own relays, `.onion` relays, can be turned off) | Done | |
| Delivery that heals itself: a broken session starts again on its own | Done: a message that finds no session is answered "reset", and the sender starts a new session and sends it again (tested) | |
| Files resume where they stopped | Done (not tried over real Tor) | |
| Cover traffic | Done: a setting; decoy messages of random size to random contacts at random times, which they drop unread | |
| "Announce when online" setting | Done: off by default; contacts' devices then send what was waiting at once | |
| Only contacts may write ("allowlist only") | Done: a setting; messages from anyone not added are dropped | |
| Blocking, and a list of blocked people in Settings | Done | |

## Attachments

| Feature | New app | Priority |
|---|---|---|
| Photos and files | Done | |
| Voice messages | Done (Opus; the old app used AAC on the phone) | |
| Take a photo with the camera from the chat | Done: on Android through the phone's camera, as in the old app, straight into NiiX's private temporary folder and never the gallery; on Linux in the app (GStreamer and the camera portal), photos and videos, a video's sound warped and its plain copy deleted once sent | |
| Videos and audio files played in the app | Done: played from memory, never written out decrypted | |
| A full-screen photo viewer | Done: pinch and move on the phone | |
| Saving, with a warning that the copy isn't protected | Done | |

## Groups

| Feature | New app | Priority |
|---|---|---|
| Groups with an admin, adding and removing people, leaving | Done | |
| Group requests from people you haven't added | Done | |
| Sender keys, with keys revoked on removal, and epochs that can't be replayed | Different: each message is sent to every member over their own Signal session, which needs no group keys to revoke; updates carry a revision that only moves forward | |
| Make someone else admin | Done | |
| Group photo | Done: anyone in the group may set or remove it, as with its name | |
| Add a group member to your contacts | Done: "Add to contacts" in the group's members | |

## Calls

| Feature | New app | Priority |
|---|---|---|
| One-to-one voice calls over Tor | Done (not tried on real Tor or real audio) | |
| **Calls only with verified contacts, after both turn calls on for each other** | Done | |
| The eight-digit code both screens show, to check nobody is in the middle | Done | |
| Ringing while NiiX is locked, with a ring key that can do nothing else; a setting to turn it off | Done: the caller's offer is tried again until the device is unlocked, and answered then | |
| Constant-rate packets, muted included | Done: constant-bitrate Opus, the same packet size and pace, silence sent while muted | |
| "Slow connection" and "Connection stalled" shown during a call | Done | |
| No call history kept | Different: missed, declined and finished calls are noted in the chat | |
| Missed-call notification that doesn't say who | Done | |
| Speaker and earpiece on the phone | Done | |
| Answering on one of several linked devices | Done | |

## On the device

| Feature | New app | Priority |
|---|---|---|
| Encrypted database (SQLCipher), key from the passcode (Argon2id) and a hardware-kept secret (StrongBox where there is one) | Done | |
| **Wrong passcodes wait longer each time**, by a clock that can't be wound back | Done: after four, 30 s rising to an hour; checked against the wall clock and the time since the device started | |
| **Locks by itself** a minute after leaving the app (Linux: after closing, or five minutes idle) | Done, never during a call; a switch turns it off | |
| Lock at once (Ctrl+L on Linux) | Done | |
| **Messages arrive while locked**, waiting encrypted until unlocked; "Disconnect when locked" | Done: direct deliveries and relay mailboxes; files wait until unlocked | |
| **Duress passcode** that wipes and opens a decoy account | Done: wipes, then opens a new account under a chosen name with a few ordinary made-up chats, dated in the past | |
| **Remote wipe** by contacts you choose | Done | |
| Wipe button on the main screen; a setting to skip the question | Done | |
| A wipe also wipes your linked devices | Done: a box to tick when asked; the wipe waits up to 15 s to reach them | |
| **Wipe if not used** for 3 hours to 7 days | Done | |
| Notifications never say who wrote or what | Done | |
| Screenshots allowed by default, with a switch to block them | Different: blocked by default, with a switch to allow them | |
| A built-in keyboard (no keyboard app sees what you type), with a switch to the phone's | Done: on Android, the old app's layouts (Latin, German, French, Spanish, Italian, Russian, Arabic, Persian); Chinese, Japanese, Korean and Thai use the phone's keyboard, which is asked not to learn | |
| Diagnostics kept in memory only | Done: the last 400 lines, erased when NiiX locks, with Copy | |
| **Encrypted backups** with a passphrase of 12 or more characters, and restoring them | Done | |
| Android's cloud backup and device-to-device transfer off | Done | |
| Starts after the phone restarts or the app updates | Done | |
| A notice when Android stopped NiiX, pointing to battery settings | Done (Android 11 and newer) | |
| Pull down to check for messages | Done: pull down on Android; "Check for messages" (Ctrl+R) on Linux | |

## Linked devices

| Feature | New app | Priority |
|---|---|---|
| Up to five more devices, phones and computers, each with its own address and keys | Done | |
| Linking by scanning or pasting a code | Done (scanning on the phone) | |
| Contacts, groups and what you send kept in step; history stays where it is | Done | |
| A computer linking another device | Done | |

## Linux

| Feature | New app | Priority |
|---|---|---|
| Flatpak | Done (not built yet) | |
| Device secret in the keyring through the Secret portal; a file only you can read where there's none, said in Settings | Done | |
| Tray icon: show, lock, quit; close and minimise to the tray | Done | |
| Start at login, hidden | Done: through the Background portal in a Flatpak | |
| Right-click a chat for its menu | Done | |
| Six themes, kept outside the encrypted data | Done | |
| Echo cancelling in calls where GStreamer's WebRTC plugin is installed | Done | |

## Look, languages, updates and the rest

| Feature | New app | Priority |
|---|---|---|
| Six themes | Done | |
| Twelve languages, following the phone (and Android's per-app language) | Done, plus a choice in Settings on both apps | |
| Signed updates, checked once a day | Changed on purpose: a new version is announced, with Download (opens the browser) and Copy link; NiiX no longer downloads or installs it, because Play Protect flags apps that install their own updates | |
| Updates over Tor | Done | |
| A setting to check for updates over a normal connection | Done: "Update over Tor", on by default (the download goes through the browser) | |
| Pre-release updates, as a setting | Done: "Include pre-releases"; `./BUILD.sh` option 3 publishes to its own channel | |
| A standby update key, for if the main one is lost | Done: made with the other keys; notices signed with either key are accepted | |
| Updating the Flatpak through Flatpak | Done | |
| About: version, source code link, feedback, donation address | Done | |
| Build script: debug, release, publish, create keys, back up keys, push source, device tests, Flathub manifest, Play bundle | Done: `./BUILD.sh`, with the old script's menu and options, setting up everything it needs by itself (packages with sudo after asking, the rest into `~/.niix-toolchain`), and the keys in `~/.keys` beside the other apps' | |
| Google Play build without the updater | Done: the `play` flavor, without the updater or the permission to install packages | |

## Not carried over, on purpose

- **Talking to the old app.** The new app is a clean break: new formats, new database, new
  protocol. Old accounts don't move over, and the two can't message each other.

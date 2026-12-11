# NiiX privacy policy

NiiX collects nothing. There is no NiiX server, no account and no analytics, crash reporting or
advertising of any kind. The developers can't see your messages, your contacts or that you use
NiiX at all.

## What stays on your device

Your name, your keys, your contacts, your messages and the files you send or receive are kept on
your device only, encrypted with a key kept in the phone's hardware keystore (Android) or the
desktop keyring (Linux), and with your passcode if you set one. Deleting the app or using any of NiiX's wipe options deletes them.

## What leaves your device, and to whom

- **To your contacts.** Messages, files, voice messages and calls go straight to the contacts
  you send them to, over the Tor network, encrypted end to end with the Signal protocol. Only you
  and they can read them. Neither side learns the other's IP address.
- **To the Tor network.** Tor relays carry the encrypted traffic. None of them can see both who
  is talking and to whom, or read what is said.
- **To public Nostr relays, when a contact is offline.** A message that can't be delivered right
  away waits, encrypted twice, on public relays (by default two reached at onion addresses, plus
  relay.damus.io and nos.lol) for up to 14 days. The relays can't read it or tell who it's from
  or for. You can choose other relays or turn this off.
- **To GitHub, to check for updates** (only the version downloaded from GitHub, never the Google
  Play or F-Droid ones). NiiX asks GitHub, over Tor unless you turn that off, whether there is a
  newer version. Nothing about you is sent.

## Permissions

Camera (photos and scanning QR codes), microphone (voice messages and calls), notifications,
running in the background (to receive messages and calls), starting at boot, showing an
incoming call on the lock screen, vibrating, and keeping the device awake during a call. Each is used only for that, and only when you use the feature. NiiX
never asks for your location, contacts, phone number or accounts.

## Children

NiiX is not directed at children under 13.

## Changes

Changes to this policy are published here, in the app's source code repository, with the date.

Last changed: 2026-12-04

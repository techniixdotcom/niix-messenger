<h1 align="center">
  <img src="fastlane/metadata/android/en-US/images/icon.png" height="96" alt="NiiX" />
</h1>

<p align="center">
  no servers, no phone number, no one in the middle
</p>

A private messenger for Android and Linux. Every message, call and file goes over Tor, straight
from your device to your contact's, encrypted end to end with the Signal protocol. There is no
NiiX server and no account: you pick a name, share your code, and that's it.

- **Nobody in between.** Each device is its own Tor onion service, so messages go from device to
  device. Nobody sees who talks to whom, and your IP address stays hidden from your contacts too
- **Signal-grade encryption** (libsignal) for messages, files, voice messages and calls, with
  safety numbers to check a contact is who they say
- **No phone number, no email.** Add people with a share code or a QR code
- **Messages still arrive when your contact is offline:** they wait, encrypted twice, on public
  relays that can't tell who they're from or for, for up to 14 days
- **Groups, voice messages, photos, files and one-to-one voice calls**, with replies, read
  receipts, deleting for everyone and disappearing messages (5 minutes, 1 hour, 1 day or 1 week)
- **Photos and videos sent without their metadata:** the place, the camera and the dates are
  removed before anything is encrypted
- **Voice messages with a warped background**, so the sound around you is harder to use to work
  out where you were
- **Locks itself:** a passcode typed on NiiX's own keyboard, screenshots blocked, and new
  messages blurred until you tap them
- **Wipes itself when it has to:** a wipe button, wipe if not used for 3 hours to 7 days, a duress
  passcode that wipes and opens a harmless decoy account, and remote wipe by contacts you choose
- **Linked devices:** use the same account on your phone and your computer
- **Six themes** and **twelve languages:** English, Arabic, German, Spanish, Persian, French,
  Italian, Japanese, Korean, Russian, Thai and Chinese
- **Update notices:** tells you when a new version is on GitHub. NiiX never installs anything
  itself; Android only takes the new APK if it has the same signing key

Android needs Android 10 or newer: download the APK from
[Releases](https://github.com/techniixdotcom/niix-messenger/releases). On Linux, install it with
Flatpak and it updates itself:

```
flatpak install --user https://techniixdotcom.github.io/niix-messenger/app.niix.NiiX.flatpakref
```

How it works: [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md). Building and releasing it:
[`docs/BUILDING.md`](docs/BUILDING.md).

## What it can't do

- **It's slower than ordinary messengers.** Everything goes through Tor: the first message after a
  while can take several seconds, and calls have a noticeable delay.
- **Your internet provider can see that you use Tor**, though not who you talk to or what you say.
- **Both sides need NiiX.** It can't message phone numbers or people on other apps.
- **No video calls and no group calls**; calls are one to one, and only with contacts who allowed
  them.
- **The voice warping makes locating a recording harder, not impossible**, and files you send as
  files go as they are.
- **No iPhone, Windows or Mac.**
- **It hasn't had an independent security audit yet.** It's built on Tor and libsignal, which are
  well studied, but NiiX's own code hasn't been checked by an outside expert.
- **A lost passcode can't be recovered**, and neither can an account without a backup.

## The Look

<p align="center">
  <img src="screens/1.jpeg" width="200" alt="NiiX home screen" />
  <img src="screens/3.jpeg" width="200" alt="NiiX adding a contact" />
  <img src="screens/4.jpeg" width="200" alt="NiiX security settings" />
</p>

<p align="center">
  <img src="screens/5.png" width="640" alt="The six NiiX themes" />
</p>

## Licence

NiiX is free software under the GNU Affero General Public License version 3: you can use, study,
change and share it, and anything you distribute built from it must stay free under the same
terms. It comes with no warranty. The full text is in [`LICENSE`](LICENSE).

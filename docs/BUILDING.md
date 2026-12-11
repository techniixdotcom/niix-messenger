# Building NiiX

The Rust rewrite of NiiX: a privacy-first messenger that talks onion service to onion service
over Tor, end-to-end encrypted with the Signal protocol.

One Rust core does everything that isn't a screen. The Linux app is Rust throughout; the Android
app is a thin Kotlin shell over the same core. This is a clean break from the Kotlin app: it does
not read its data or speak its protocol.

## Status

Every stage is done: the whole core (keys, storage, encryption, messaging, groups, voice
messages, linked devices, calls), the Tor transport, the Linux app, the Android app (written,
not built yet), signed update notices on both (Android announces a new version, Linux installs it through Flatpak), the Flatpak, the Google Play build and the
release scripts, six themes, the tray, QR codes and twelve languages. Every feature of the old
app is in, checked one by one in [docs/PARITY.md](PARITY.md). See
[docs/ARCHITECTURE.md](ARCHITECTURE.md) for the stages, what has been decided, and what
has not been verified yet.

## Build, test and release

Everything goes through one script. Run it and pick from the menu:

```
./BUILD.sh
```

```
What would you like to do?
  1) Build the signed release APK (asks for the version)
  2) Build and publish the release APK to GitHub Releases (asks for the version)
  3) Build and publish a pre-release APK (asks for the version; offered only with "Include pre-releases" on)
  4) Build the debug APK (no signing key needed; asks for the version)
  5) Install the built APK on a connected phone (shows the real error if it fails)
  6) Run tests on a connected phone (installs the debug APK and watches it for 30 seconds)
  7) Run the test suite (formatting, lints and every test)
  8) Build and start the Linux app
  9) Build the Linux Flatpak (asks for the version)
 10) Build both, the release APK and the Linux Flatpak (asks for the version)
 11) Build both and publish them on one GitHub release (asks for the version)
 12) Build the Google Play bundle (.aab, no self-updater; asks for the version)
 13) Push source to GitHub (no release)
 14) Set the version for the next release
 15) Package a source archive for a reviewer (no keys)
 16) Write the Flathub submission for the published version
 17) Create signing keys (once, before your first signed build)
 18) Show the signing keys
 19) Back up all signing keys (~/.keys)
 20) Delete all build output
 21) Set up everything needed, and nothing else
Enter a number [1-21]:
```

Every option also works directly, such as `./BUILD.sh --publish` or `./BUILD.sh --release
--target=both`; `./BUILD.sh --help` lists them. Everything is written to `build.log` too.

**Nothing has to be installed first.** The script sets up what the chosen option needs:

- From your distribution, with `sudo` after asking once (Arch, Debian, Ubuntu, Fedora and
  openSUSE): the compilers, `protoc`, `cmake` and `perl`; GTK 4, libadwaita and GStreamer for
  the Linux app; `flatpak` and `flatpak-builder`; the GitHub CLI and GnuPG for publishing. On
  Arch that is `pacman -S --needed`; if pacman can't find a package, run `sudo pacman -Syu`
  first.
- Into `~/.niix-toolchain`, without root, checked against published checksums, and reused by
  every later run: Rust (the version in `rust-toolchain.toml`, through rustup, unless rustup
  is installed already), Java 21, the Android SDK, platform, build tools and NDK, and
  `cargo-ndk`. An SDK or JDK already set up there by the old app's build script is used as it is.

**Keys** live outside the project, in `~/.keys`, and the ones the old app's build script made
are used as they are: the Android key all apps share (`~/.keys/android`), the update key
(`~/.keys/niix/update-signing-key.pem`) and the Google Play upload key
(`~/.keys/niix/keystore-play.properties`). Nothing is copied, moved or replaced. Only what the
old app never had is made, in `~/.keys/niix-rs`: the standby update key (or give the old one's
public half, from the old project's `update-key.pub`, as `NIIX_UPDATE_STANDBY`) and the GPG key
that signs the Flatpak repository. Option 17 makes whatever is missing; a signed build offers to.
The keys that were exposed with the old app's original key files are refused. Back them up (option 19) to two offline places: without them no
update can be signed again, and anyone who has them can sign one.

**The version** is asked first, right after the menu and before anything is set up or built,
by every option that says so. The script looks up the newest release on GitHub (releases and
tags, through the GitHub CLI if it is signed in, otherwise GitHub's public API) and shows it with
this folder's version:

```
Version (GitHub: 0.1.3; this folder: 0.1.3) [Enter for 0.1.4]:
```

Enter takes the suggestion: the one after GitHub's newest, or this folder's version if that is
higher already. A version that isn't higher than GitHub's newest is refused; what you choose is
written into `Cargo.toml` and `Cargo.lock`. Option 14 does only this. If GitHub can't be reached,
a build that isn't published goes on after a warning; publishing looks the releases up again
once signed in to GitHub, and stops if the version isn't higher. `./BUILD.sh --release
--version=1.2.3` (or `NIIX_VERSION=1.2.3`) answers the question in advance.

**Publishing** asks for the GitHub repository once (remembered in `~/.config/niix-rs`), the
version (as above) and a line of notes before anything is set up or built. Only when the build
worked does it put the source on GitHub, as one normal commit on top of what is there (never force-pushed, so the
history stays): the files that belong to the source are mirrored exactly, `screens/` and
`.github/` stay as GitHub has them, and anything else there is listed and kept unless you
agree to remove it. It is checked for anything key-shaped, and the changes are shown before
you confirm the push. Then it publishes the release tagged `v<version>` at that commit: the
APK with its signed update notice, and with option 11 the Flatpak repository on GitHub Pages.
Every file is checked on GitHub afterwards (size and SHA-256, uploaded again if a transfer
broke), and so is that the release is the latest one, which is where the apps look.
Installed apps find the new version themselves: Linux installs it through Flatpak, Android tells
the person and links to the APK. People install the Linux app with:

```
flatpak install --user https://<owner>.github.io/<repository>/app.niix.NiiX.flatpakref
```

and the Android app from the APK attached to the release. It installs as `app.niix.rs`, beside
the old Kotlin app rather than over it.

**Google Play** (option 12): the first time, choose Play App Signing in the Play Console and
give it the upload key's certificate (`~/.keys/niix-rs/play-upload.p12`), then upload
`dist/NiiX-<version>.aab`.

**Flathub** (option 16, after a release is published): writes the manifest and the list of
crates into `flathub/`. Fork https://github.com/flathub/flathub, add both files on a branch
named `app.niix.NiiX`, and open a pull request against its `new-pr` branch.

## Google Play and F-Droid

Every release APK build also makes two folders, ready for the stores:

- `dist/google-play/`: the bundle signed with your Google Play upload key, the release notes in
  Play's format, and the store listing (name, descriptions, icon, feature graphic, screenshots),
  with `UPLOAD.md` saying where each goes in the Play Console and what to answer the first time.
- `dist/f-droid/`: the build recipe `app.niix.rs.yml` to send to F-Droid once, with `SUBMIT.md`
  saying how. F-Droid builds NiiX from this repository's tags itself and finds each new version
  in `android/version.properties`; pre-releases are passed by.

The texts and pictures both stores show live in `fastlane/metadata/android/en-US` (F-Droid reads
them from the repository; the Play folder is copied from them). The notes you give a version are
written into `changelogs/<version code>.txt` there. Google Play's build and F-Droid's have no
update checker (`play` and `fdroid` flavours): the stores deliver their updates.

## Running the Linux app

Option 8 builds and starts it. Its data is in `~/.local/share/niix`. The tray icon needs a
desktop with a tray (StatusNotifierItem): KDE and most others have one; GNOME needs the
AppIndicator extension. Without one, closing the window quits NiiX. Taking photos and videos
uses the camera through V4L2 or PipeWire; in the Flatpak, through the camera portal, which asks
the first time. To try a second account on the same computer, give it its own folder:
`NIIX_DATA_DIR=/tmp/niix-second cargo run --release -p niix-linux`.

The scripts in `scripts/` are what `BUILD.sh` runs; they can be run on their own too, with the
settings they print when something is missing.

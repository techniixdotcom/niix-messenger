# NiiX @VERSION@ for F-Droid

F-Droid doesn't take an APK from you: it builds NiiX itself from the source on GitHub, at the
tag `v@VERSION@`, and signs it with its own key. What you send it is the build recipe,
`app.niix.rs.yml`. The texts, icon and screenshots it shows come from the `fastlane` folder in the
repository at that tag (a copy is here so you can see them).

## Before you send it

Publish @VERSION@ first (`./BUILD.sh`, option 2 or 11): that pushes the source with the `fastlane`
folder and `android/version.properties`, and makes the tag `v@VERSION@` F-Droid builds from.

## Sending it, once

1. Make an account on gitlab.com and fork https://gitlab.com/fdroid/fdroiddata
2. In your fork, add this folder's `app.niix.rs.yml` as `metadata/app.niix.rs.yml`.
3. Optionally check it the way F-Droid will, in your fork with fdroidserver installed:
   `fdroid readmeta`, `fdroid lint app.niix.rs`, `fdroid build -v -l app.niix.rs`
4. Open a merge request to fdroiddata with the "App inclusion" template and fill it in. NiiX
   is AGPL-3.0, has no trackers, no Google services and no non-free dependencies; it connects to
   Tor, and to public Nostr relays for offline delivery.
5. Answer the reviewers there. They often ask for small changes to the recipe.

## After that

Nothing. The recipe tells F-Droid to check this repository's tags: each time you publish a
version, F-Droid finds the new `v<version>` tag, reads the version from
`android/version.properties`, and builds and publishes it by itself, usually within a few days.

## Good to know

- F-Droid's NiiX is signed with F-Droid's key, so it and the GitHub or Google Play ones can't
  update each other. Moving between them means backup, uninstall, restore.
- It is built with the `fdroid` flavour, which has no update checker: F-Droid updates it.

# NiiX @VERSION@ for Google Play

Everything here goes into the Play Console (play.google.com/console), each file where its name
says.

| File | Where it goes |
|---|---|
| `NiiX-@VERSION@.aab` | Test and release → a track (Internal, Closed or Production) → Create new release → App bundles |
| `release-notes.txt` | The same release → Release notes (paste it as it is, tags included) |
| `store-listing/app-name.txt` | Grow users → Store presence → Main store listing → App name |
| `store-listing/short-description.txt` | … → Short description |
| `store-listing/full-description.txt` | … → Full description |
| `store-listing/app-icon-512.png` | … → Graphics → App icon |
| `store-listing/feature-graphic-1024x500.png` | … → Graphics → Feature graphic |
| `store-listing/phone-screenshots/` | … → Phone screenshots (all of them, in order) |

The bundle is version @VERSION@ (version code @CODE@), signed with your Google Play upload key, and
has no update checker: Google Play updates it.

## The first time only

1. **Create the app:** Home → Create app. Name NiiX, default language English (United States),
   App, Free.
2. **App signing:** keep Play App Signing (the default). The first bundle you upload registers
   your upload key; Google then signs what it delivers with a key of its own. So a NiiX from
   Google Play and one from GitHub can't update each other: switching means backing up,
   uninstalling and restoring.
3. **App content** (Policy → App content), each section once:
   - **Privacy policy:** `https://github.com/@REPO@/blob/main/PRIVACY.md`
   - **Ads:** No.
   - **App access:** All functionality is available without special access (there is no login).
   - **Content rating:** category Communication; users can talk to each other and share
     pictures: Yes; it shares no location and has no purchases.
   - **Target audience:** 18 and over (keeps it out of the Families rules).
   - **Data safety:** no data collected and no data shared. Google's rules leave out data that is
     sent end to end encrypted, which is everything NiiX sends; nothing goes to the developer or
     to anyone else. Encrypted in transit: yes. Users can ask for deletion: data is only on the
     device and is deleted with the app or by NiiX's wipe options.
   - **Government app:** No. **Financial features:** none. **Health:** none.
   - **Foreground service permissions:** NiiX declares *special use* (staying connected to Tor
     to receive messages and calls while the app is closed; there is no push service) and
     *microphone* (voice calls continuing with the screen off). Google may ask for a short
     video of each in use.
   - **Full-screen intent:** used for incoming calls only.
4. **Testing before production:** a personal developer account made after 13 November 2023 has
   to run a closed test with at least 12 testers, opted in for 14 days in a row, before it can
   apply for production. Upload this bundle to the Closed testing track first.

## Every new version

Upload the new `NiiX-<version>.aab` with its `release-notes.txt` to the track, review and roll out.
The store listing only needs updating when the texts or pictures change.

## Before Google reviews it

NiiX asks to be left out of battery optimisation, so it can keep receiving while the phone
sleeps. Google allows that only for some kinds of apps, and messaging without a push service is a
case it may question. If a review objects, the reply is that NiiX has no server and can't use
Firebase push without giving up its privacy, so it has to stay connected over Tor.

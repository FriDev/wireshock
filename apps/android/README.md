# WireShock for Android

The APK opens the live WireShock PWA as a Trusted Web Activity in a compatible
Android browser. Select hosted WireShock or enter the HTTPS address of a
self-hosted server. To switch servers later, long-press the WireShock launcher
icon and choose **Connection**. The app remembers your server, and backing out
of the browser returns you to Android.

Sign in using the methods your server offers. The APK uses the browser's
WireShock session and existing Web Push subscriptions. Upgrading from the old
Android wrapper can require signing in again and enabling Web Push once under
**Settings → Notifications**.

Use **Notification actions** in that section to choose any pair of **Reply**,
**Archive**, and **Mark as read** on this device. Chromium on Android can show
two actions. Inline replies depend on browser support. Where text input is
unavailable, tapping Reply opens the message. Use **Send test notification**
to check that the browser delivers a push notification.

Notification timing starts when the server detects the new message. The
mail provider's sync or push configuration determines that detection time.

## Build and release

With JDK 17, Gradle 8.11.1 and Android SDK platform 36 installed:

```sh
cd apps/android
gradle :app:assembleDebug :app:lintDebug
```

The **Android APK** workflow builds a debug APK for pull requests and manual
runs. A `v*` tag builds a release APK and attaches it, its SHA-256 checksum,
and its signing certificate fingerprint to the corresponding GitHub release.

Set `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`,
and `ANDROID_KEY_PASSWORD` in the repository's release secrets. Keep the same
signing key across releases so Android can install upgrades in place.

## Verify a WireShock server

Set `ANDROID_SIGNING_SHA256` on hosted WireShock or
`WIRESHOCK_ANDROID_SIGNING_SHA256` on a self-hosted server to the APK's signing
certificate digest from `apksigner verify --print-certs`. The server publishes
`/.well-known/assetlinks.json` with the `delegate_permission/common.handle_all_urls`
relation. Use the digest of the exact installed build. Debug and release
certificates have different fingerprints.

A compatible browser verifies that association before it opens the URL
fullscreen and delegates notifications to the APK. A server with an unverified
association opens with the browser's toolbar and uses browser-managed push. For
a server-specific fullscreen build, also add your domain to the APK's
`asset_statements` in `app/src/main/res/values/strings.xml`.

The browser-backed app uses WireShock's existing VAPID/Web Push setup. Native
Android push configuration applies to older WebView builds.

[Trusted Web Activity integration guide](https://developer.chrome.com/docs/android/trusted-web-activity/integration-guide/)

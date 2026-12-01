# WireShock for Android

The Android app opens the live WireShock web app. On first launch, choose
WireShock or enter the HTTPS origin of a self-hosted WireShock server.
Use the sign-in methods the server has enabled. For email sign-in, enter the
six-digit code in the app. Passkeys require the server setup below.

Android displays mail notifications with **Reply**, **Mark as read**, and
**Archive**. They share the current WireShock session and respect each mailbox's
notification preferences. The connection screen shows mailbox and unread counts
and links to Android's notification settings.

When live notifications are configured, WireShock sends a high-priority Android
push as soon as it detects mail, from the same server event that sends PWA
notifications. Each installation gets encrypted data and can show the message
and its actions as soon as the push arrives. Connection → Send a test
notification exercises that delivery path.

WireShock also checks for new mail while open and schedules fallback background
checks. Android schedules background work at intervals of at least 15 minutes
and may delay checks while idle. Reopen the app after force-stopping it.
Notification actions queued offline run when connectivity returns and the same
account is still signed in.

The web app is loaded live and its service worker checks for updates. Current
WireShock servers apply the new web build automatically when the inbox is idle.
An open composer, settings screen, or pending outbox defers the reload. Native
notification checks use the API independently of the web build.

## Build and release

With JDK 17, Gradle 8.11.1 and Android SDK platform 35 installed:

```sh
cd apps/android
gradle :app:assembleDebug :app:lintDebug
```

The **Android APK** workflow builds a debug APK for pull requests and manual
runs. A `v*` tag builds a release APK and attaches it, its SHA-256 checksum, and
its signing certificate fingerprint to the corresponding GitHub release.

Set `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`,
and `ANDROID_KEY_PASSWORD` in the repository's release secrets. Keep the same
signing key across APK releases so Android can install upgrades in place.

## Enable passkeys for the APK

Set `ANDROID_SIGNING_SHA256` on the hosted server or
`WIRESHOCK_ANDROID_SIGNING_SHA256` on a self-hosted server to the deployed APK's
signing certificate SHA-256 fingerprint from `apksigner verify --print-certs`
(the certificate digest, distinct from the APK file checksum). This configures
both WebAuthn origin verification and `/.well-known/assetlinks.json`. The
association must be served on the WebAuthn relying party domain over HTTPS. If
your relying party ID uses a parent domain, serve the same association on that
domain too. Self-hosted servers need the association to support passkey sign-in
in the APK. Install a current Android System WebView for passkey support.

The app supports email codes, passkeys, and Google sign-in when the selected
server offers them. Google opens in the system browser. After authenticating,
tap **Return to WireShock** to finish sign-in in the app. WireShock's Android
OAuth endpoints issue a short-lived authorization code bound to the app's PKCE
challenge. The app exchanges the code for its own WireShock session. Google's
existing WireShock callback and client credentials are used on the server.

Open **Settings → Android connection** in WireShock or long-press its launcher
icon and choose **Connection** to switch servers or manage notifications.

[Android WebView passkey setup](https://developer.android.com/identity/sign-in/credential-manager-webview)

## Enable live Android push

Enable the Firebase Cloud Messaging API in a Firebase project. Add an Android
app with package name `com.wireshock.android`. Set these variables on the
hosted server. Prefix each name with `WIRESHOCK_` on a self-hosted server.

| Variable | Value |
| --- | --- |
| `ANDROID_FCM_APP_ID` | The Android app's Firebase App ID |
| `ANDROID_FCM_API_KEY` | The Android app's API key |
| `ANDROID_FCM_SERVICE_ACCOUNT_JSON` | Secret. Service-account JSON with permission to send FCM messages in the project |

Each self-hosted server can use its own Firebase project with the same APK.
The client obtains public app configuration from the selected server after
sign-in. The service-account key stays on the server. Android devices need
Google Play services for FCM. Delivery timing follows the server's mail
detection cadence and the device's connectivity.

[FCM HTTP v1 setup](https://firebase.google.com/docs/cloud-messaging/send/v1-api)

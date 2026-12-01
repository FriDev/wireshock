package com.wireshock.android;

import android.content.Context;
import android.content.SharedPreferences;
import android.net.Uri;
import android.util.Base64;

import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.security.SecureRandom;

final class AndroidSignIn {
    static final String CLIENT = "com.wireshock.android";
    static final String REDIRECT = CLIENT + ":/oauth2redirect";
    private static final long TIMEOUT_MS = 15 * 60_000;

    static Uri authorize(Context context, String origin, String invite) {
        String state = random();
        String verifier = random();
        WireShock.state(context).edit().putString("oauth_state", state)
            .putString("oauth_verifier", verifier).putString("oauth_origin", origin)
            .putLong("oauth_expires", System.currentTimeMillis() + TIMEOUT_MS).apply();
        Uri.Builder uri = Uri.parse(origin + "/api/auth/android/authorize").buildUpon()
            .appendQueryParameter("client_id", CLIENT)
            .appendQueryParameter("redirect_uri", REDIRECT)
            .appendQueryParameter("response_type", "code")
            .appendQueryParameter("state", state)
            .appendQueryParameter("code_challenge_method", "S256")
            .appendQueryParameter("code_challenge", challenge(verifier));
        if (invite != null && !invite.isEmpty()) uri.appendQueryParameter("invite", invite);
        return uri.build();
    }

    static boolean isCallback(Uri uri) {
        return uri != null && CLIENT.equals(uri.getScheme()) && "/oauth2redirect".equals(uri.getPath())
            && uri.getEncodedAuthority() == null && uri.getEncodedFragment() == null;
    }

    static String takeVerifier(Context context, String origin, Uri uri) {
        SharedPreferences prefs = WireShock.state(context);
        String state = uri.getQueryParameter("state");
        String expected = prefs.getString("oauth_state", "");
        if (state == null || expected.isEmpty() || !expected.equals(state)
            || !origin.equals(prefs.getString("oauth_origin", ""))
            || System.currentTimeMillis() >= prefs.getLong("oauth_expires", 0)) return null;
        String verifier = prefs.getString("oauth_verifier", null);
        clear(context);
        return verifier;
    }

    static void clear(Context context) {
        WireShock.state(context).edit().remove("oauth_state").remove("oauth_verifier")
            .remove("oauth_origin").remove("oauth_expires").apply();
    }

    private static String random() {
        byte[] bytes = new byte[32];
        new SecureRandom().nextBytes(bytes);
        return encode(bytes);
    }

    private static String challenge(String verifier) {
        try {
            return encode(MessageDigest.getInstance("SHA-256").digest(verifier.getBytes(StandardCharsets.US_ASCII)));
        } catch (NoSuchAlgorithmException impossible) {
            throw new IllegalStateException(impossible);
        }
    }

    private static String encode(byte[] bytes) {
        return Base64.encodeToString(bytes, Base64.URL_SAFE | Base64.NO_PADDING | Base64.NO_WRAP);
    }
}

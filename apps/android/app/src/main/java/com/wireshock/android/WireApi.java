package com.wireshock.android;

import android.webkit.CookieManager;

import org.json.JSONException;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Map;

final class WireApi {
    final String origin;

    WireApi(String origin) {
        this.origin = origin;
    }

    JSONObject optionalGet(String path) throws IOException, JSONException {
        return request(path, null, null, null, true);
    }

    JSONObject get(String path, String owner) throws IOException, JSONException {
        return request(path, owner, null);
    }

    String sessionCookie() {
        String cookies = CookieManager.getInstance().getCookie(origin + "/api/auth/session");
        if (cookies != null) {
            for (String cookie : cookies.split(";")) {
                String value = cookie.trim();
                if (value.startsWith("ws_session=") && value.length() > "ws_session=".length()) return value;
            }
        }
        return "";
    }

    String owner() throws IOException, JSONException {
        JSONObject user = get("/api/auth/session", null).optJSONObject("user");
        return user == null ? "" : user.getString("id");
    }

    JSONObject request(String path, String owner, JSONObject payload) throws IOException, JSONException {
        return request(path, owner, payload == null ? null : payload.toString(), "application/json", false);
    }

    JSONObject exchangeSignIn(String code, String verifier) throws IOException, JSONException {
        String form = new android.net.Uri.Builder()
            .appendQueryParameter("client_id", AndroidSignIn.CLIENT)
            .appendQueryParameter("redirect_uri", AndroidSignIn.REDIRECT)
            .appendQueryParameter("grant_type", "authorization_code")
            .appendQueryParameter("code", code)
            .appendQueryParameter("code_verifier", verifier)
            .build().getEncodedQuery();
        return request("/api/auth/android/token", null, form, "application/x-www-form-urlencoded", false);
    }

    private JSONObject request(String path, String owner, String payload, String contentType, boolean optional)
        throws IOException, JSONException {
        String url = origin + path;
        CookieManager cookies = CookieManager.getInstance();
        String cookie = cookies.getCookie(url);
        HttpURLConnection connection = (HttpURLConnection) new URL(url).openConnection();
        connection.setInstanceFollowRedirects(false);
        connection.setConnectTimeout(10_000);
        connection.setReadTimeout(15_000);
        connection.setRequestProperty("Accept", "application/json");
        connection.setRequestProperty("Cache-Control", "no-store");
        if (cookie != null) connection.setRequestProperty("Cookie", cookie);
        if (owner != null) connection.setRequestProperty("X-WireShock-Account", owner);
        try {
            if (payload != null) {
                connection.setRequestMethod("POST");
                connection.setDoOutput(true);
                connection.setRequestProperty("Content-Type", contentType);
                connection.setRequestProperty("X-WireShock", "1");
                byte[] bytes = payload.getBytes(StandardCharsets.UTF_8);
                connection.setFixedLengthStreamingMode(bytes.length);
                try (OutputStream output = connection.getOutputStream()) {
                    output.write(bytes);
                }
            }

            int status = connection.getResponseCode();
            if (optional && status == 404) return null;
            if (status < 200 || status >= 300) throw new HttpError(status);
            // A response from an old session must never overwrite a newer cookie
            // after the user signs out or signs into a different mailbox.
            if (!java.util.Objects.equals(cookie, cookies.getCookie(url))) throw new HttpError(401);
            for (Map.Entry<String, List<String>> header : connection.getHeaderFields().entrySet()) {
                if ("Set-Cookie".equalsIgnoreCase(header.getKey())) {
                    for (String value : header.getValue()) cookies.setCookie(url, value);
                    cookies.flush();
                }
            }
            try (InputStream input = connection.getInputStream();
                 ByteArrayOutputStream output = new ByteArrayOutputStream()) {
                byte[] buffer = new byte[8192];
                int count;
                while ((count = input.read(buffer)) != -1) {
                    if (output.size() + count > 8 * 1024 * 1024) throw new IOException("Response too large");
                    output.write(buffer, 0, count);
                }
                String body = output.toString(StandardCharsets.UTF_8.name());
                if (optional && "null".equals(body.trim())) return null;
                return body.isEmpty() ? new JSONObject() : new JSONObject(body);
            }
        } finally {
            connection.disconnect();
        }
    }

    static final class HttpError extends IOException {
        final int status;

        HttpError(int status) {
            this.status = status;
        }

        boolean transientFailure() {
            return status == 408 || status == 429 || status >= 500;
        }
    }
}

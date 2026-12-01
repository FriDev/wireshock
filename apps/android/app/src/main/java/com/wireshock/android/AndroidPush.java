package com.wireshock.android;

import android.content.Context;
import android.content.SharedPreferences;
import android.util.Base64;

import com.google.android.gms.tasks.Tasks;
import com.google.firebase.FirebaseApp;
import com.google.firebase.FirebaseOptions;
import com.google.firebase.messaging.FirebaseMessaging;

import org.json.JSONException;
import org.json.JSONObject;

import java.io.IOException;
import java.security.SecureRandom;
import java.util.UUID;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;

final class AndroidPush {
    private static final long REFRESH_MS = TimeUnit.HOURS.toMillis(6);
    private static final long RETRY_MS = TimeUnit.MINUTES.toMillis(5);
    private static final long ACTIVE_MS = TimeUnit.HOURS.toMillis(12);
    static final int BASE64_FLAGS = Base64.URL_SAFE | Base64.NO_WRAP | Base64.NO_PADDING;

    static boolean connected(Context context) {
        long registered = WireShock.state(context).getLong("push_registered", 0);
        return registered > 0 && System.currentTimeMillis() - registered < ACTIVE_MS;
    }

    static void restore(Context context) {
        SharedPreferences prefs = WireShock.state(context);
        if (!WireShock.connection(context).equals(prefs.getString("push_config_origin", ""))) return;
        String cached = prefs.getString("push_config", "");
        if (cached.isEmpty()) return;
        try {
            initialize(context, new JSONObject(cached));
        } catch (JSONException | IllegalArgumentException | IllegalStateException error) {
            prefs.edit().remove("push_config").remove("push_registered").remove("push_checked").apply();
            // A fresh authenticated check downloads current server settings.
        }
    }

    private static void initialize(Context context, JSONObject config) throws JSONException {
        FirebaseOptions options = new FirebaseOptions.Builder()
            .setApplicationId(config.getString("app_id"))
            .setApiKey(config.getString("api_key"))
            .setProjectId(config.getString("project_id"))
            .setGcmSenderId(config.getString("sender_id"))
            .build();
        FirebaseApp current;
        try {
            current = FirebaseApp.getInstance();
        } catch (IllegalStateException missing) {
            current = null;
        }
        if (current != null && !current.getOptions().equals(options)) {
            current.delete();
            current = null;
        }
        if (current == null) FirebaseApp.initializeApp(context, options);
    }

    static void renew(Context context, WireApi api, String owner) {
        SharedPreferences prefs = WireShock.state(context);
        long now = System.currentTimeMillis();
        if (now - prefs.getLong("push_registered", 0) < REFRESH_MS
            || now - prefs.getLong("push_checked", 0) < RETRY_MS) return;

        synchronized (WireShock.STATE_LOCK) {
            if (!current(context, api.origin, owner)) return;
            prefs.edit().putLong("push_checked", now).apply();
        }
        try {
            JSONObject config = api.optionalGet("/api/push/android/config");
            if (config == null || !MailNotifications.enabled(context)) {
                unregister(context, api, owner, prefs.getString("installation", ""));
                synchronized (WireShock.STATE_LOCK) {
                    if (current(context, api.origin, owner)) {
                        prefs.edit().remove("push_key").putLong("push_checked", now + REFRESH_MS - RETRY_MS).apply();
                    }
                }
                return;
            }
            String key;
            String installation;
            synchronized (WireShock.STATE_LOCK) {
                if (!current(context, api.origin, owner)) return;
                initialize(context, config);
                key = prefs.getString("push_key", "");
                if (key.isEmpty() || !api.origin.equals(prefs.getString("push_config_origin", ""))) {
                    byte[] random = new byte[32];
                    new SecureRandom().nextBytes(random);
                    key = Base64.encodeToString(random, BASE64_FLAGS);
                }
                installation = installation(context);
                prefs.edit().putString("push_config", config.toString())
                    .putString("push_config_origin", api.origin).putString("push_key", key).apply();
            }
            String token = Tasks.await(FirebaseMessaging.getInstance().getToken(), 12, TimeUnit.SECONDS);
            if (!current(context, api.origin, owner)) return;
            api.request("/api/push/android/register", owner, new JSONObject()
                .put("token", token).put("installation", installation).put("key", key));
            synchronized (WireShock.STATE_LOCK) {
                if (current(context, api.origin, owner)) prefs.edit().putLong("push_registered", now).apply();
            }
        } catch (IOException | JSONException | ExecutionException | TimeoutException
                 | IllegalStateException | IllegalArgumentException ignored) {
            // The inbox delta check still works when registration is unavailable.
            invalidate(context, api.origin, owner);
        } catch (InterruptedException stopped) {
            Thread.currentThread().interrupt();
        }
    }

    static void refresh(Context context) {
        WireShock.state(context).edit().remove("push_registered").remove("push_checked").apply();
        WireShock.checkNow(context, "mail-register");
    }

    static void unregister(Context context, WireApi api, String owner, String installation) {
        if (!installation.isEmpty()) {
            try {
                api.request("/api/push/android/unregister", owner, new JSONObject()
                    .put("installation", installation));
            } catch (IOException | JSONException ignored) {
                // The previous key cannot be used to show mail after sign-out.
            }
        }
        invalidate(context, api.origin, owner);
    }

    static String installation(Context context) {
        SharedPreferences prefs = WireShock.state(context);
        String id = prefs.getString("installation", "");
        if (!id.isEmpty()) return id;
        id = UUID.randomUUID().toString();
        prefs.edit().putString("installation", id).apply();
        return id;
    }

    private static void invalidate(Context context, String origin, String owner) {
        synchronized (WireShock.STATE_LOCK) {
            if (current(context, origin, owner)) {
                WireShock.state(context).edit().remove("push_registered").apply();
            }
        }
    }

    private static boolean current(Context context, String origin, String owner) {
        return origin.equals(WireShock.connection(context))
            && owner.equals(WireShock.state(context).getString("owner", ""));
    }
}

package com.wireshock.android;

import android.content.SharedPreferences;
import android.util.Base64;

import androidx.annotation.NonNull;

import com.google.firebase.messaging.FirebaseMessagingService;
import com.google.firebase.messaging.RemoteMessage;

import org.json.JSONException;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;

import javax.crypto.Cipher;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.SecretKeySpec;

public final class PushService extends FirebaseMessagingService {
    @Override
    public void onNewToken(@NonNull String token) {
        AndroidPush.refresh(this);
    }

    @Override
    public void onDeletedMessages() {
        AndroidPush.refresh(this);
    }

    @Override
    public void onMessageReceived(@NonNull RemoteMessage incoming) {
        String encrypted = incoming.getData().get("sealed");
        if (encrypted == null || encrypted.length() > 4096 || !MailNotifications.enabled(this)) return;

        synchronized (WireShock.STATE_LOCK) {
            SharedPreferences prefs = WireShock.state(this);
            String origin = WireShock.connection(this);
            String owner = prefs.getString("owner", "");
            String key = prefs.getString("push_key", "");
            if (owner.isEmpty() || key.isEmpty() || origin.isEmpty()
                || new WireApi(origin).sessionCookie().isEmpty()) return;
            try {
                byte[] data = Base64.decode(encrypted, AndroidPush.BASE64_FLAGS);
                if (data.length < 28) return;
                Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
                cipher.init(Cipher.DECRYPT_MODE,
                    new SecretKeySpec(Base64.decode(key, AndroidPush.BASE64_FLAGS), "AES"),
                    new GCMParameterSpec(128, data, 0, 12));
                byte[] raw = cipher.doFinal(data, 12, data.length - 12);
                JSONObject payload = new JSONObject(new String(raw, StandardCharsets.UTF_8));
                if (!origin.equals(payload.getString("origin")) || !owner.equals(payload.getString("owner"))) return;

                if (payload.optBoolean("test")) {
                    MailNotifications.test(this);
                    return;
                }
                JSONObject snapshot = new JSONObject(prefs.getString("snapshot", "{}"));
                JSONObject seen = MailCheck.section(snapshot, "notified");
                String id = payload.getString("message_id");
                if (seen.has(id)) return;
                MailNotifications.showPayload(this, origin, owner, id, payload.getString("title"),
                    payload.getString("subject"), payload.getString("body"), payload.getInt("unread"));
                long now = System.currentTimeMillis();
                seen.put(id, now);
                MailCheck.section(snapshot, "active").put(id, new JSONObject()
                    .put("account", payload.getString("account"))
                    .put("folder", payload.getString("folder"))
                    .put("category", payload.getString("category"))
                    .put("date", now));
                prefs.edit().putString("snapshot", snapshot.toString()).apply();
            } catch (GeneralSecurityException | JSONException | IllegalArgumentException ignored) {
                // Ignore stale, malformed or unauthenticated delivery data.
            }
        }
    }
}

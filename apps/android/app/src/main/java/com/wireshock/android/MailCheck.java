package com.wireshock.android;

import android.app.NotificationManager;
import android.content.Context;
import android.content.SharedPreferences;

import androidx.annotation.NonNull;
import androidx.work.Worker;
import androidx.work.WorkerParameters;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.IOException;
import java.util.Iterator;
import java.util.concurrent.TimeUnit;

public final class MailCheck extends Worker {
    private static final Object CHECK_LOCK = new Object();
    private static final long LOOKBACK = TimeUnit.DAYS.toMillis(2);

    public MailCheck(@NonNull Context context, @NonNull WorkerParameters parameters) {
        super(context, parameters);
    }

    @NonNull
    @Override
    public Result doWork() {
        synchronized (CHECK_LOCK) {
            try {
                return check();
            } catch (WireApi.HttpError error) {
                return error.status == 401 ? Result.success() : Result.retry();
            } catch (IOException | JSONException error) {
                return Result.retry();
            }
        }
    }

    private Result check() throws IOException, JSONException {
        Context context = getApplicationContext();
        SharedPreferences prefs = WireShock.state(context);
        String origin = WireShock.connection(context);
        if (isStopped() || origin.isEmpty()) return Result.success();

        WireApi api = new WireApi(origin);
        String cookie = api.sessionCookie();
        String owner = cookie.isEmpty() ? "" : api.owner();
        JSONObject snapshot;
        synchronized (WireShock.STATE_LOCK) {
            if (!origin.equals(WireShock.connection(context)) || !cookie.equals(api.sessionCookie())) {
                return Result.success();
            }
            if (!owner.equals(prefs.getString("owner", ""))) {
                WireShock.clearInbox(context);
                prefs.edit().putString("owner", owner).apply();
            }
            snapshot = new JSONObject(prefs.getString("snapshot", "{}"));
        }
        if (owner.isEmpty()) return Result.success();
        AndroidPush.renew(context, api, owner);

        boolean reset = false;
        boolean bootstrap = !snapshot.has("cursor");
        for (int page = 0; page < 16 && !isStopped(); page++) {
            String query = bootstrap ? "since=0&bootstrap=1&limit=100"
                : "since=" + snapshot.getLong("cursor") + "&limit=250";
            JSONObject changes = api.get("/api/changes?" + query, owner);
            if (changes.optBoolean("reset")) {
                bootstrap = true;
                reset = true;
                continue;
            }
            synchronized (WireShock.STATE_LOCK) {
                if (!origin.equals(WireShock.connection(context))
                    || !owner.equals(prefs.getString("owner", "")) || isStopped()) return Result.success();
                snapshot = new JSONObject(prefs.getString("snapshot", "{}"));
                if (reset) {
                    snapshot.remove("folders");
                    snapshot.remove("accounts");
                }
                apply(context, origin, owner, snapshot, changes, bootstrap);
                prefs.edit().putString("snapshot", snapshot.toString()).apply();
            }
            if (!changes.getBoolean("more")) return Result.success();
            bootstrap = false;
            reset = false;
        }
        return isStopped() ? Result.success() : Result.retry();
    }

    private static void apply(Context context, String origin, String owner, JSONObject snapshot,
                              JSONObject changes, boolean bootstrap) throws JSONException {
        JSONObject accounts = section(snapshot, "accounts");
        JSONObject folders = section(snapshot, "folders");
        JSONObject seen = section(snapshot, "seen");
        JSONObject active = section(snapshot, "active");
        JSONObject notified = section(snapshot, "notified");
        JSONArray removedAccounts = changes.getJSONArray("deleted_accounts");
        JSONArray removedFolders = changes.getJSONArray("deleted_folders");
        for (int i = 0; i < removedAccounts.length(); i++) accounts.remove(removedAccounts.getString(i));
        for (int i = 0; i < removedFolders.length(); i++) folders.remove(removedFolders.getString(i));
        JSONArray accountUpdates = changes.getJSONArray("accounts");
        JSONArray folderUpdates = changes.getJSONArray("folders");
        for (int i = 0; i < accountUpdates.length(); i++) {
            JSONObject account = accountUpdates.getJSONObject(i);
            accounts.put(account.getString("id"), account.getString("notify"));
        }
        for (int i = 0; i < folderUpdates.length(); i++) {
            JSONObject folder = folderUpdates.getJSONObject(i);
            if ("inbox".equals(folder.getString("role"))) {
                folders.put(folder.getString("id"), new JSONObject()
                    .put("owner", folder.getString("account_id")).put("unread", folder.getInt("unread")));
            } else {
                folders.remove(folder.getString("id"));
            }
        }
        int unread = 0;
        for (Iterator<String> it = folders.keys(); it.hasNext();) {
            JSONObject folder = folders.getJSONObject(it.next());
            if (accounts.has(folder.getString("owner"))) unread += folder.getInt("unread");
        }
        NotificationManager notifications = context.getSystemService(NotificationManager.class);
        for (Iterator<String> it = active.keys(); it.hasNext();) {
            String id = it.next();
            JSONObject entry = active.getJSONObject(id);
            String mode = accounts.optString(entry.getString("account"));
            if (!folders.has(entry.getString("folder")) || !allows(mode, entry.getString("category"))) {
                notifications.cancel(id, MailNotifications.MESSAGE);
                it.remove();
            }
        }
        JSONArray removed = changes.getJSONArray("deleted_messages");
        for (int i = 0; i < removed.length(); i++) {
            String id = removed.getString(i);
            notifications.cancel(id, MailNotifications.MESSAGE);
            active.remove(id);
        }

        long now = System.currentTimeMillis();
        long cutoff = now - LOOKBACK;
        long started = bootstrap ? now : snapshot.getLong("started");
        JSONArray messages = changes.getJSONArray("messages");
        for (int i = 0; i < messages.length(); i++) {
            JSONObject mail = messages.getJSONObject(i);
            String id = mail.getString("id");
            String account = mail.getString("account_id");
            String folder = mail.getString("folder_id");
            String category = mail.getString("category");
            long date = mail.getLong("date");
            boolean eligible = folders.has(folder) && allows(accounts.optString(account), category)
                && !mail.optBoolean("search_only") && !mail.getJSONObject("flags").getBoolean("seen");
            if (!eligible && active.has(id)) {
                notifications.cancel(id, MailNotifications.MESSAGE);
                active.remove(id);
            }
            if (MailNotifications.enabled(context) && eligible && !seen.has(id) && !notified.has(id) && !bootstrap && date >= Math.max(cutoff, started)) {
                MailNotifications.show(context, origin, owner, mail, unread);
                notified.put(id, now);
                active.put(id, new JSONObject().put("account", account).put("folder", folder)
                    .put("category", category).put("date", now));
            }
            if (date >= cutoff) seen.put(id, date);
        }
        prune(seen, cutoff, false);
        prune(notified, cutoff, false);
        prune(active, cutoff, true);
        snapshot.put("cursor", changes.getLong("cursor")).put("unread", unread)
            .put("started", started).put("checked", now);
    }

    private static boolean allows(String mode, String category) {
        return "all".equals(mode) || ("people".equals(mode) && "people".equals(category));
    }

    static JSONObject section(JSONObject snapshot, String name) throws JSONException {
        JSONObject section = snapshot.optJSONObject(name);
        if (section != null) return section;
        section = new JSONObject();
        snapshot.put(name, section);
        return section;
    }

    private static void prune(JSONObject section, long cutoff, boolean active) throws JSONException {
        for (Iterator<String> it = section.keys(); it.hasNext();) {
            String id = it.next();
            long date = active ? section.getJSONObject(id).getLong("date") : section.getLong(id);
            if (date < cutoff) it.remove();
        }
    }
}

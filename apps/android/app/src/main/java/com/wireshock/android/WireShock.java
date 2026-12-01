package com.wireshock.android;

import android.app.Application;
import android.app.NotificationManager;
import android.content.Context;
import android.content.SharedPreferences;

import androidx.work.Constraints;
import androidx.work.ExistingPeriodicWorkPolicy;
import androidx.work.ExistingWorkPolicy;
import androidx.work.NetworkType;
import androidx.work.OneTimeWorkRequest;
import androidx.work.PeriodicWorkRequest;
import androidx.work.WorkManager;

import java.net.URI;
import java.util.Locale;
import java.util.concurrent.TimeUnit;

public final class WireShock extends Application {
    static final String HOSTED = "https://app.wireshock.com";
    static final Constraints ONLINE = new Constraints.Builder()
        .setRequiredNetworkType(NetworkType.CONNECTED).build();
    static final Object STATE_LOCK = new Object();

    static SharedPreferences state(Context context) {
        return context.getSharedPreferences("wireshock", MODE_PRIVATE);
    }

    @Override
    public void onCreate() {
        super.onCreate();
        AndroidPush.restore(this);
    }

    static String origin(String input) {
        try {
            URI uri = URI.create(input.trim());
            if (!"https".equalsIgnoreCase(uri.getScheme()) || uri.getHost() == null
                || uri.getRawUserInfo() != null || uri.getPort() == 0 || uri.getPort() > 65535) {
                return "";
            }
            int port = uri.getPort();
            return "https://" + uri.getHost().toLowerCase(Locale.ROOT)
                + (port == -1 || port == 443 ? "" : ":" + port);
        } catch (IllegalArgumentException error) {
            return "";
        }
    }

    static String connection(Context context) {
        return state(context).getString("connection", "");
    }

    static void schedule(Context context) {
        WorkManager work = WorkManager.getInstance(context);
        work.enqueueUniquePeriodicWork("mail-background", ExistingPeriodicWorkPolicy.KEEP,
            new PeriodicWorkRequest.Builder(MailCheck.class, 15, TimeUnit.MINUTES)
                .setInitialDelay(15, TimeUnit.MINUTES).setConstraints(ONLINE).build());
        checkNow(context, "mail-now");
    }

    static void checkNow(Context context, String name) {
        WorkManager.getInstance(context).enqueueUniqueWork(name, ExistingWorkPolicy.KEEP,
            new OneTimeWorkRequest.Builder(MailCheck.class).setConstraints(ONLINE).build());
    }

    static void clearInbox(Context context) {
        state(context).edit().remove("owner").remove("snapshot")
            .remove("push_key").remove("push_registered").remove("push_checked").apply();
        context.getSystemService(NotificationManager.class).cancelAll();
    }
}

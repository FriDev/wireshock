package com.wireshock.android;

import android.app.RemoteInput;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.Bundle;

import androidx.work.Data;
import androidx.work.ExistingWorkPolicy;
import androidx.work.OneTimeWorkRequest;
import androidx.work.WorkManager;

import java.nio.charset.StandardCharsets;
import java.util.UUID;

public final class MailActionReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        String action = intent.getAction();
        String origin = intent.getStringExtra("origin");
        String owner = intent.getStringExtra("owner");
        String id = intent.getStringExtra("message");
        if (origin == null || !origin.equals(WireShock.connection(context)) || owner == null
            || !owner.equals(WireShock.state(context).getString("owner", "")) || id == null) return;
        String text = "";
        if ("reply".equals(action)) {
            Bundle results = RemoteInput.getResultsFromIntent(intent);
            CharSequence input = results == null ? null : results.getCharSequence(MailNotifications.REPLY_TEXT);
            if (input == null || input.toString().trim().isEmpty()) return;
            text = input.toString();
            if (text.getBytes(StandardCharsets.UTF_8).length > 8192) {
                MailNotifications.failed(context, origin, owner, id, true);
                return;
            }
        } else if (!"mark_read".equals(action) && !"archive".equals(action)) {
            return;
        }
        Data data = new Data.Builder().putString("origin", origin).putString("owner", owner)
            .putString("message", id).putString("action", action).putString("text", text)
            .putString("operation", UUID.randomUUID().toString()).build();
        WorkManager.getInstance(context).enqueueUniqueWork(intent.getDataString(), ExistingWorkPolicy.KEEP,
            new OneTimeWorkRequest.Builder(MailAction.class).setConstraints(WireShock.ONLINE)
                .setInputData(data).build());
    }
}

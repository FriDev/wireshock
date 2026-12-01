package com.wireshock.android;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.RemoteInput;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;

import org.json.JSONException;
import org.json.JSONObject;

final class MailNotifications {
    static final int MESSAGE = 1;
    private static final String CHANNEL = "new-mail";
    static final String REPLY_TEXT = "reply_text";

    static boolean enabled(Context context) {
        NotificationManager manager = manager(context);
        NotificationChannel channel = manager.getNotificationChannel(CHANNEL);
        return manager.areNotificationsEnabled()
            && (channel == null || channel.getImportance() != NotificationManager.IMPORTANCE_NONE);
    }

    static void createChannel(Context context) {
        manager(context).createNotificationChannel(new NotificationChannel(
            CHANNEL, "New mail", NotificationManager.IMPORTANCE_DEFAULT));
    }

    static void show(Context context, String origin, String owner, JSONObject mail, int unread)
        throws JSONException {
        String id = mail.getString("id");
        JSONObject from = mail.getJSONObject("from");
        String sender = from.isNull("name") ? "" : from.optString("name", "");
        if (sender.trim().isEmpty()) sender = from.getString("email");
        String subject = mail.getString("subject");
        showPayload(context, origin, owner, id, sender, subject,
            subject + "\n" + mail.getString("snippet"), unread);
    }

    static void showPayload(Context context, String origin, String owner, String id, String sender,
                            String subject, String body, int unread) {
        createChannel(context);
        if (subject.trim().isEmpty()) subject = "(No subject)";
        Notification notification = new Notification.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.mail_badge)
            .setColor(0xff1d6bf3)
            .setContentTitle(sender)
            .setContentText(subject)
            .setStyle(new Notification.BigTextStyle().bigText(body))
            .setContentIntent(open(context, origin, owner, id))
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setCategory(Notification.CATEGORY_EMAIL)
            .setAutoCancel(true)
            .setOnlyAlertOnce(true)
            .setNumber(unread)
            .addAction(action(context, origin, owner, id, "reply", "Reply"))
            .addAction(action(context, origin, owner, id, "mark_read", "Mark as read"))
            .addAction(action(context, origin, owner, id, "archive", "Archive"))
            .build();
        manager(context).notify(id, MESSAGE, notification);
    }

    private static Notification.Action action(Context context, String origin, String owner, String id,
                                              String action, String label) {
        Intent intent = new Intent(context, MailActionReceiver.class)
            .setAction(action)
            .setData(identity(origin, owner, id, action))
            .putExtra("origin", origin).putExtra("owner", owner).putExtra("message", id);
        boolean reply = "reply".equals(action);
        int flags = PendingIntent.FLAG_UPDATE_CURRENT
            | (reply ? PendingIntent.FLAG_MUTABLE : PendingIntent.FLAG_IMMUTABLE);
        Notification.Action.Builder builder = new Notification.Action.Builder(
            null, label, PendingIntent.getBroadcast(context, 0, intent, flags));
        if (reply) builder.addRemoteInput(new RemoteInput.Builder(REPLY_TEXT).setLabel("Write a reply").build());
        if (Build.VERSION.SDK_INT >= 28) {
            int semantic;
            switch (action) {
                case "reply":
                    semantic = Notification.Action.SEMANTIC_ACTION_REPLY;
                    break;
                case "mark_read":
                    semantic = Notification.Action.SEMANTIC_ACTION_MARK_AS_READ;
                    break;
                default:
                    semantic = Notification.Action.SEMANTIC_ACTION_ARCHIVE;
            }
            builder.setSemanticAction(semantic);
        }
        if (Build.VERSION.SDK_INT >= 31) builder.setAuthenticationRequired(true);
        return builder.build();
    }

    static PendingIntent open(Context context, String origin, String owner, String id) {
        Intent intent = new Intent(context, MainActivity.class)
            .setData(identity(origin, owner, id, "open"))
            .putExtra("origin", origin).putExtra("owner", owner).putExtra("message", id)
            .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        return PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE);
    }

    static void test(Context context) {
        createChannel(context);
        PendingIntent open = PendingIntent.getActivity(context, 0,
            new Intent(context, MainActivity.class), PendingIntent.FLAG_IMMUTABLE);
        manager(context).notify("test", MESSAGE, new Notification.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.mail_badge)
            .setContentTitle("WireShock")
            .setContentText("Notifications are working.")
            .setContentIntent(open)
            .setAutoCancel(true)
            .build());
    }

    static void failed(Context context, String origin, String owner, String id, boolean reply) {
        createChannel(context);
        manager(context).notify(id, MESSAGE, new Notification.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.mail_badge)
            .setContentTitle(reply ? "Reply wasn’t sent" : "Mail action couldn’t be completed")
            .setContentText("Open WireShock to try again.")
            .setContentIntent(open(context, origin, owner, id))
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setAutoCancel(true)
            .build());
    }

    private static Uri identity(String origin, String owner, String id, String action) {
        return Uri.parse(origin).buildUpon().appendPath("android").appendPath(owner)
            .appendPath(id).appendPath(action).build();
    }

    private static NotificationManager manager(Context context) {
        return context.getSystemService(NotificationManager.class);
    }
}

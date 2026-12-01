package com.wireshock.android;

import android.app.NotificationManager;
import android.content.Context;

import androidx.annotation.NonNull;
import androidx.work.Worker;
import androidx.work.WorkerParameters;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.IOException;
import java.util.Locale;

public final class MailAction extends Worker {
    public MailAction(@NonNull Context context, @NonNull WorkerParameters parameters) {
        super(context, parameters);
    }

    @NonNull
    @Override
    public Result doWork() {
        Context context = getApplicationContext();
        String origin = getInputData().getString("origin");
        String owner = getInputData().getString("owner");
        String id = getInputData().getString("message");
        String action = getInputData().getString("action");
        boolean reply = "reply".equals(action);
        if (origin == null || owner == null || id == null || !current(context, origin, owner)) {
            return Result.failure();
        }

        try {
            WireApi api = new WireApi(origin);
            long message = Long.parseLong(id);
            String operation = getInputData().getString("operation");
            if (reply) {
                sendReply(api, owner, message, operation);
            } else {
                api.request("/api/messages/actions", owner, new JSONObject()
                    .put("client_op_id", operation).put("ids", new JSONArray().put(message))
                    .put("action", new JSONObject().put("type", action)));
            }
        } catch (WireApi.HttpError error) {
            if (error.transientFailure() && getRunAttemptCount() < 4) return Result.retry();
            return failed(context, origin, owner, id, reply);
        } catch (IOException error) {
            if (getRunAttemptCount() < 4) return Result.retry();
            return failed(context, origin, owner, id, reply);
        } catch (JSONException | NumberFormatException error) {
            return failed(context, origin, owner, id, reply);
        }
        synchronized (WireShock.STATE_LOCK) {
            if (current(context, origin, owner)) {
                context.getSystemService(NotificationManager.class).cancel(id, MailNotifications.MESSAGE);
                WireShock.schedule(context);
            }
        }
        return Result.success();
    }

    private void sendReply(WireApi api, String owner, long id, String operation)
        throws IOException, JSONException {
        JSONObject detail = api.get("/api/messages/" + id, owner);
        JSONObject summary = detail.getJSONObject("summary");
        JSONArray recipients = detail.getJSONArray("reply_to");
        if (recipients.length() == 0) recipients = new JSONArray().put(summary.getJSONObject("from"));
        String subject = summary.getString("subject");
        if (!subject.toLowerCase(Locale.ROOT).startsWith("re:")) subject = "Re: " + subject;
        api.request("/api/send", owner, new JSONObject()
            .put("client_op_id", operation).put("account_id", summary.getString("account_id"))
            .put("to", recipients).put("cc", new JSONArray()).put("bcc", new JSONArray())
            .put("subject", subject).put("text", getInputData().getString("text"))
            .put("reply_to_id", id).put("attachments", new JSONArray()));
    }

    private Result failed(Context context, String origin, String owner, String id, boolean reply) {
        synchronized (WireShock.STATE_LOCK) {
            if (current(context, origin, owner) && MailNotifications.enabled(context)) {
                MailNotifications.failed(context, origin, owner, id, reply);
            }
        }
        return Result.failure();
    }

    private static boolean current(Context context, String origin, String owner) {
        return origin.equals(WireShock.connection(context))
            && owner.equals(WireShock.state(context).getString("owner", ""));
    }
}

package dev.makepad.android;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.SystemClock;
import android.util.Log;

/**
 * Hands Google Play services' cloud messages and registration results (FCM) to the Rust
 * handlers registered for their actions. Only Play services may send to it, and it takes
 * nothing else, so no app reaches the handlers of other actions through it.
 */
public final class MakepadCloudMessagingReceiver extends BroadcastReceiver {
    private static final String LOG_TAG = "Makepad";
    private static final String ACTION_RECEIVE = "com.google.android.c2dm.intent.RECEIVE";
    private static final String ACTION_REGISTRATION = "com.google.android.c2dm.intent.REGISTRATION";
    // What Firebase's receiver answers for an intent it can't handle.
    private static final int RESULT_ERROR = 500;

    @Override
    public void onReceive(Context context, Intent intent) {
        long receivedAt = SystemClock.uptimeMillis();
        String action = intent.getAction();
        if (!ACTION_RECEIVE.equals(action) && !ACTION_REGISTRATION.equals(action)) {
            Log.w(LOG_TAG, "MakepadCloudMessagingReceiver dropped an intent with the action " + action);
            return;
        }
        // Play services reads the result of its ordered broadcasts. Like Firebase's receiver, we
        // answer RESULT_OK once we have the message, and it has to be set before goAsync().
        if (isOrderedBroadcast()) {
            setResultCode(intent.getExtras() != null ? Activity.RESULT_OK : RESULT_ERROR);
        }
        Context appContext = context.getApplicationContext();
        MakepadNative.onProcessStart(appContext);
        MakepadBackground.dispatchBroadcast(appContext, intent, goAsync(), receivedAt);
    }
}

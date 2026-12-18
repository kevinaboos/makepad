package dev.makepad.android;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ResolveInfo;
import android.os.SystemClock;
import android.util.Log;

import java.util.HashMap;

/**
 * Hands broadcasts from other apps to the Rust handler registered for their action, like
 * MakepadReceiver does for the app's own. It takes only the actions in its own intent filter:
 * Android delivers an explicit intent whatever its action (the check Android 13 added is off
 * by default), which would otherwise let any app reach the handlers of actions meant only for
 * MakepadReceiver.
 */
public final class MakepadExportedReceiver extends BroadcastReceiver {
    private static final String LOG_TAG = "Makepad";
    // Whether each action is in our intent filter, which can't change while the process runs.
    private static final HashMap<String, Boolean> IS_DECLARED = new HashMap<>();

    @Override
    public void onReceive(Context context, Intent intent) {
        long receivedAt = SystemClock.uptimeMillis();
        Context appContext = context.getApplicationContext();
        String action = intent.getAction();
        if (action == null || !isDeclared(appContext, action)) {
            Log.w(LOG_TAG, "MakepadExportedReceiver dropped an intent whose action isn't in its intent filter: " + action);
            return;
        }
        MakepadNative.onProcessStart(appContext);
        MakepadBackground.dispatchBroadcast(appContext, intent, goAsync(), receivedAt);
    }

    @SuppressWarnings("deprecation")
    private static boolean isDeclared(Context appContext, String action) {
        Boolean isDeclared = IS_DECLARED.get(action);
        if (isDeclared == null) {
            isDeclared = false;
            Intent query = new Intent(action).setPackage(appContext.getPackageName());
            for (ResolveInfo info : appContext.getPackageManager().queryBroadcastReceivers(query, 0)) {
                if (info.activityInfo != null && MakepadExportedReceiver.class.getName().equals(info.activityInfo.name)) {
                    isDeclared = true;
                    break;
                }
            }
            IS_DECLARED.put(action, isDeclared);
        }
        return isDeclared;
    }
}

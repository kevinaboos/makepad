package dev.makepad.android;

import android.app.Service;
import android.content.Intent;
import android.os.Binder;
import android.os.IBinder;

/**
 * Raises the app to the importance of another app that binds it, like a UnifiedPush
 * distributor does before it sends a message. While raised, the app may start services, so
 * MakepadBackground's keep-alive service can hold the process for the work that message starts.
 *
 * Distributors hold no common permission to require, so any app can bind or start it. Another
 * app can crash this app's process by starting it with startForegroundService(), since it has
 * no notification to call startForeground() with. UnifiedPush's own connector service can be
 * crashed the same way.
 */
public final class MakepadBindService extends Service {
    private final IBinder binder = new Binder();

    @Override
    public IBinder onBind(Intent intent) {
        return binder;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        // It's exported, and a start would keep the process running until something stops it.
        // After a startForegroundService(), stopping crashes the process, but staying started
        // would only delay that until the foreground service timeout.
        stopSelf(startId);
        return START_NOT_STICKY;
    }
}

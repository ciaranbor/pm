package dev.pm.app.ui

import android.os.Looper
import androidx.compose.ui.test.junit4.ComposeTestRule
import java.time.Duration
import org.robolectric.Shadows.shadowOf

/**
 * [ComposeTestRule.waitUntil] for a condition the app meets on the main thread. Robolectric's
 * paused looper runs its queue only when idled, and `waitUntil` never idles it, so a coroutine
 * resuming on `Dispatchers.Main` from another thread after the last idle would wait out the
 * timeout; this runs the queue before each check. Each check also moves the looper's clock by
 * `step`, which stands still otherwise, for app code that waits with `delay` on the main thread.
 */
fun ComposeTestRule.waitOnMain(
    timeoutMillis: Long,
    step: Duration = Duration.ZERO,
    condition: () -> Boolean,
) =
    waitUntil(timeoutMillis) {
        shadowOf(Looper.getMainLooper()).idleFor(step)
        condition()
    }

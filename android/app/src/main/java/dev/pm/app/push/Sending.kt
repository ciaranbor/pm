package dev.pm.app.push

import dev.pm.app.api.mayHaveLanded
import dev.pm.app.api.reason
import kotlin.time.Duration
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.withTimeout

/** A send from a notification's action, which has seconds before Android may kill the process. */
internal object Sending {
    /**
     * `send`'s result within `within`, else what `failed` makes of why not, and whether the send
     * may still have reached the server.
     */
    suspend fun <T> attempt(
        within: Duration,
        failed: (why: String, mayHaveLanded: Boolean) -> T,
        send: suspend () -> T,
    ): T =
        try {
            withTimeout(within) { send() }
        } catch (e: TimeoutCancellationException) {
            failed("no answer in time", true)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            failed(e.reason(), e.mayHaveLanded())
        }
}

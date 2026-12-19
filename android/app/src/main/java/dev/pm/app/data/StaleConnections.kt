package dev.pm.app.data

import java.util.concurrent.atomic.AtomicLong
import okhttp3.ConnectionPool
import okhttp3.Interceptor

/**
 * Drops `pool`'s idle connections before the next request once they are [suspect]: after the app
 * was in the background or the network changed, a pooled connection may be dead without having
 * failed, and a GET on one waits out the whole read timeout, which OkHttp doesn't retry. The
 * eviction runs on the next request's own thread, before it takes a connection, so no request
 * started after [suspect] can reuse one.
 */
class StaleConnections(private val pool: ConnectionPool) {
    private val suspected = AtomicLong()
    @Volatile private var evicted = 0L

    fun suspect() {
        suspected.incrementAndGet()
    }

    val interceptor = Interceptor { chain ->
        val mark = suspected.get()
        if (mark != evicted) {
            synchronized(this) {
                if (evicted < mark) {
                    pool.evictAll()
                    evicted = mark
                }
            }
        }
        chain.proceed(chain.request())
    }
}

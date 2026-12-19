package dev.pm.app.data

import mockwebserver3.MockResponse
import mockwebserver3.MockWebServer
import okhttp3.OkHttpClient
import okhttp3.Request
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Before
import org.junit.Test

class StaleConnectionsTest {
    private val server = MockWebServer()
    private val base = OkHttpClient()
    private val stale = StaleConnections(base.connectionPool)
    private val http = base.newBuilder().addInterceptor(stale.interceptor).build()

    @Before fun setUp() = server.start()

    @After fun tearDown() = server.close()

    /** The index of the server-side connection the request came in on. */
    private fun get(): Int {
        server.enqueue(MockResponse.Builder().body("ok").build())
        http.newCall(Request.Builder().url(server.url("/")).build()).execute().use {
            it.body.string()
        }
        return server.takeRequest().connectionIndex
    }

    @Test
    fun a_request_after_a_suspicion_opens_a_new_connection_and_the_next_reuses_it() {
        val first = get()
        assertEquals("an idle connection is reused", first, get())
        stale.suspect()
        val fresh = get()
        assertEquals("the suspect connection is dropped", first + 1, fresh)
        assertEquals("one eviction per suspicion", fresh, get())
    }
}

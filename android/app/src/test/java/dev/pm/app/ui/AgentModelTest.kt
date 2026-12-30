package dev.pm.app.ui

import androidx.lifecycle.viewModelScope
import dev.pm.app.OpenStream
import dev.pm.app.SNAPSHOT
import dev.pm.app.api.PmClient
import dev.pm.app.eventually
import dev.pm.app.model.Item
import dev.pm.app.model.Pairing
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.minutes
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestResult
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import mockwebserver3.Dispatcher
import mockwebserver3.MockResponse
import mockwebserver3.MockWebServer
import mockwebserver3.RecordedRequest
import mockwebserver3.SocketEffect
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Before
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class AgentModelTest {
    private val server = MockWebServer()
    private val stream = OpenStream()
    private lateinit var model: AgentModel
    private val network = MutableSharedFlow<Unit>(extraBufferCapacity = 1)

    @Before
    fun setUp() {
        Dispatchers.setMain(StandardTestDispatcher())
        server.start()
        val client = PmClient(Pairing(server.url("/").toString().trimEnd('/'), "pixel", "tok"))
        model = AgentModel(client, "app", "login", "implementer", network)
    }

    @After
    fun tearDown() {
        stream.release()
        server.close()
        Dispatchers.resetMain()
    }

    /**
     * Runs `body`, then ends the model's coroutines, waiting out each call in flight to resume on
     * Main.
     */
    private fun modelTest(body: suspend TestScope.() -> Unit): TestResult = runTest {
        body()
        model.viewModelScope.cancel()
        eventually { model.viewModelScope.coroutineContext.job.isCompleted }
    }

    private fun page(ids: List<String>, before: String?, after: String?): MockResponse {
        val items = ids.joinToString(",") { """{"id":"$it","kind":"user","text":"$it"}""" }
        val cursors =
            listOf("before" to before, "after" to after).joinToString(",") { (k, v) ->
                "\"$k\":${v?.let { "\"$it\"" } ?: "null"}"
            }
        return MockResponse.Builder().body("""{"items":[$items],$cursors}""").build()
    }

    private val shown
        get() = model.chat.value as? ChatState.Shown

    private val ids
        get() = shown?.conversation?.items?.map { it.id }

    @Test
    fun a_conversation_that_starts_as_the_watch_opens_is_read_again() = modelTest {
        server.enqueue(
            MockResponse.Builder()
                .code(404)
                .body("""{"error":"the agent has no conversation yet"}""")
                .build()
        )
        server.enqueue(stream.response("snapshot" to SNAPSHOT))
        server.enqueue(page(listOf("1"), before = null, after = "c1"))
        model.start()
        eventually { ids == listOf("1") }
        assertEquals("c1", shown!!.conversation.after)
    }

    @Test
    fun paging_back_continues_past_an_empty_page() = modelTest {
        server.enqueue(page(listOf("3"), before = "c2", after = "c3"))
        server.enqueue(stream.response("snapshot" to SNAPSHOT))
        model.start()
        eventually { shown?.live == true }

        server.enqueue(page(emptyList(), before = "c1", after = null))
        server.enqueue(page(listOf("1"), before = null, after = null))
        model.older()
        eventually { ids == listOf("1", "3") }
        assertNull(shown!!.conversation.before)
    }

    @Test
    fun a_reset_replaces_the_conversation() = modelTest {
        server.enqueue(page(listOf("1", "2"), before = null, after = "c2"))
        val reset =
            """{"project":"app","scope":"login","agent":"implementer","reset":true,
            "items":[{"id":"a","kind":"assistant","text":"fresh"}],"before":null,"after":"x1"}"""
        server.enqueue(stream.response("snapshot" to SNAPSHOT, "transcript" to reset))
        model.start()
        eventually { ids == listOf("a") }
        assertEquals(Item.Assistant("a", null, "fresh"), shown!!.conversation.items.single())
        assertEquals("x1", shown!!.conversation.after)
    }

    @Test
    fun an_unreadable_page_fails_the_chat_rather_than_the_app() = modelTest {
        server.enqueue(MockResponse.Builder().body("not json").build())
        model.start()
        eventually { model.chat.value is ChatState.Failed }
    }

    @Test
    fun a_network_change_reopens_the_watch_from_where_it_was() = modelTest {
        server.enqueue(page(listOf("3"), before = "c2", after = "c3"))
        server.enqueue(stream.response("snapshot" to SNAPSHOT))
        model.start()
        eventually { shown?.live == true }

        server.enqueue(stream.response("snapshot" to SNAPSHOT))
        network.tryEmit(Unit)
        eventually { server.requestCount == 3 }
        server.takeRequest()
        server.takeRequest()
        val reopened = server.takeRequest()
        assertEquals("/v1/events", reopened.url.encodedPath)
        assertEquals("c3", reopened.url.queryParameter("after"))
        assertEquals(listOf("3"), ids)
    }

    @Test
    fun queued_text_is_seen_once_the_conversation_holds_it() = modelTest {
        server.enqueue(MockResponse.Builder().body("""{"delivery":"queued"}""").build())
        model.send("deploy it\n")
        eventually { model.outbox.value == Outbox.Queued("deploy it\n") }
        val posted = server.takeRequest()
        assertEquals("/v1/agents/app/login/implementer/input", posted.url.encodedPath)
        assertEquals("""{"text":"deploy it\n"}""", posted.body?.utf8())

        server.enqueue(page(listOf("1"), before = null, after = "c1"))
        val typed =
            """{"project":"app","scope":"login","agent":"implementer",
            "items":[{"id":"u","kind":"user","text":"deploy it"}],"after":"c2"}"""
        server.enqueue(stream.response("snapshot" to SNAPSHOT, "transcript" to typed))
        model.start()
        eventually { model.outbox.value == Outbox.Seen("deploy it\n") }
    }

    @Test
    fun the_first_text_to_a_new_agent_is_seen_once_its_conversation_starts() = modelTest {
        server.enqueue(
            MockResponse.Builder()
                .code(404)
                .body("""{"error":"the agent has no conversation yet"}""")
                .build()
        )
        val started =
            """{"project":"app","scope":"login","agent":"implementer","reset":true,
            "items":[{"id":"u","kind":"user","text":"hello"}],"before":null,"after":"c1"}"""
        server.enqueue(
            stream.response("snapshot" to SNAPSHOT, later = listOf("transcript" to started))
        )
        server.enqueue(page(emptyList(), before = null, after = null))
        model.start()
        // The page read, the stream, and the page read again once the stream opened.
        eventually { shown?.live == true && server.requestCount == 3 }

        server.enqueue(
            MockResponse.Builder().body("""{"delivery":"sent","confirmed":false}""").build()
        )
        model.send("hello")
        eventually { model.outbox.value == Outbox.Sent("hello") }
        stream.sendLater()
        eventually { model.outbox.value == Outbox.Seen("hello") }
    }

    @Test
    fun the_first_text_to_a_new_agent_is_seen_when_a_reconnect_reads_it() = modelTest {
        server.enqueue(
            MockResponse.Builder()
                .code(404)
                .body("""{"error":"the agent has no conversation yet"}""")
                .build()
        )
        server.enqueue(stream.response("snapshot" to SNAPSHOT))
        server.enqueue(page(emptyList(), before = null, after = null))
        model.start()
        eventually { shown?.live == true && server.requestCount == 3 }

        server.enqueue(
            MockResponse.Builder().body("""{"delivery":"sent","confirmed":false}""").build()
        )
        model.send("hello")
        eventually { model.outbox.value == Outbox.Sent("hello") }
        server.enqueue(page(listOf("hello"), before = null, after = "c1"))
        server.enqueue(stream.response("snapshot" to SNAPSHOT))
        network.tryEmit(Unit)
        eventually { model.outbox.value == Outbox.Seen("hello") }
    }

    @Test
    fun a_refused_send_says_why_and_keeps_the_text() = modelTest {
        server.enqueue(
            MockResponse.Builder()
                .code(409)
                .body("""{"error":"a dialog is up (permission prompt)","refused":"asking"}""")
                .build()
        )
        model.send("yes")
        eventually { model.outbox.value is Outbox.Failed }
        assertEquals(
            Outbox.Failed("yes", "a dialog is up (permission prompt)"),
            model.outbox.value,
        )
    }

    @Test
    fun a_failed_send_is_sent_again_on_retry() = modelTest {
        server.enqueue(MockResponse.Builder().code(502).body("""{"error":"bad gateway"}""").build())
        model.send("yes")
        eventually { model.outbox.value is Outbox.Failed }
        server.enqueue(MockResponse.Builder().body("""{"delivery":"sent"}""").build())
        model.retrySend()
        eventually { model.outbox.value == Outbox.Sent("yes") }
        assertEquals(
            List(2) { "\"yes\"" in server.takeRequest().body?.utf8().orEmpty() },
            listOf(true, true),
        )
    }

    @Test
    fun the_same_words_said_before_the_send_are_not_taken_for_it() = modelTest {
        server.enqueue(page(listOf("yes"), before = null, after = "c1"))
        server.enqueue(stream.response("snapshot" to SNAPSHOT))
        model.start()
        eventually { shown?.live == true }

        server.enqueue(
            MockResponse.Builder().body("""{"delivery":"sent","confirmed":false}""").build()
        )
        model.send("yes")
        eventually { model.outbox.value !is Outbox.Sending }
        assertEquals(Outbox.Sent("yes"), model.outbox.value)
    }

    @Test
    fun a_page_read_after_the_send_is_not_taken_for_it() = modelTest {
        server.enqueue(
            MockResponse.Builder().body("""{"delivery":"sent","confirmed":false}""").build()
        )
        model.send("yes")
        eventually { model.outbox.value == Outbox.Sent("yes") }

        server.enqueue(page(listOf("yes"), before = null, after = "c1"))
        server.enqueue(stream.response("snapshot" to SNAPSHOT))
        model.start()
        eventually { shown?.live == true }
        assertEquals(Outbox.Sent("yes"), model.outbox.value)
    }

    private val permission =
        """{"id":"d1","kind":"permission","tool":"Bash","detail":"cargo publish",
        "choices":[{"id":"allow","label":"Yes"},{"id":"deny","label":"No","takes_message":true}]}"""
    private val plan =
        """{"id":"d2","kind":"plan","plan":"# Plan","subagent":"a1",
        "choices":[{"id":"auto","label":"Yes"},{"id":"keep-planning","label":"No"}]}"""

    private fun dialogs(vararg dialogs: String) =
        MockResponse.Builder().body("""{"dialogs":[${dialogs.joinToString(",")}]}""").build()

    private val open
        get() = model.dialogs.value.map { it.id }

    @Test
    fun several_dialogs_are_read_once_and_each_answered_as_itself() = modelTest {
        server.enqueue(dialogs(permission, plan))
        model.dialogNamed("d2")
        eventually { open == listOf("d1", "d2") }
        model.dialogNamed("d1")
        assertEquals(
            "/v1/agents/app/login/implementer/dialogs",
            server.takeRequest().url.encodedPath,
        )
        assertEquals("a1", model.dialogs.value[1].subagent)

        server.enqueue(MockResponse.Builder().body("""{"answered":true}""").build())
        model.answer(model.dialogs.value[0], "deny", message = "dry-run first")
        eventually { open == listOf("d2") && model.answering.value == null }
        val posted = server.takeRequest()
        assertEquals("POST", posted.method)
        assertEquals(
            """{"id":"d1","choice":"deny","message":"dry-run first"}""",
            posted.body?.utf8(),
        )
        assertEquals("You chose: No \u2014 \u201cdry-run first\u201d", model.answered.value)
        assertEquals(2, server.requestCount)
        assertNull(model.notice.value)
    }

    @Test
    fun a_read_racing_an_answer_does_not_bring_its_dialog_back() = modelTest {
        server.enqueue(dialogs(permission))
        model.dialogNamed("d1")
        eventually { open == listOf("d1") }
        server.enqueue(MockResponse.Builder().body("""{"answered":true}""").build())
        model.answer(model.dialogs.value[0], "allow")
        eventually { open.isEmpty() && model.answering.value == null }

        server.enqueue(dialogs(permission, plan))
        model.dialogNamed("d2")
        eventually { open == listOf("d2") }
    }

    private val answered = MockResponse.Builder().body("""{"answered":true}""").build()

    private fun refusedAnswered() =
        MockResponse.Builder()
            .code(409)
            .body("""{"error":"the dialog is no longer up","refused":"answered"}""")
            .build()

    @Test
    fun an_answer_that_fails_while_its_dialog_stays_up_says_why_and_is_sent_again_on_retry() =
        modelTest {
            server.enqueue(dialogs(permission))
            model.dialogNamed("d1")
            eventually { open == listOf("d1") }

            server.enqueue(
                MockResponse.Builder().code(502).body("""{"error":"bad gateway"}""").build()
            )
            server.enqueue(dialogs(permission))
            model.answer(model.dialogs.value[0], "allow")
            eventually { model.answerFailure.value != null && model.answering.value == null }
            assertEquals(false, model.answerFailure.value?.unsure)
            assertEquals(listOf("d1"), open)

            server.enqueue(answered)
            model.retryAnswer()
            eventually { open.isEmpty() }
            server.takeRequest()
            val bodies = List(3) { server.takeRequest() }.filter { it.method == "POST" }
            assertEquals(bodies[0].body?.utf8(), bodies[1].body?.utf8())
            assertEquals("You chose: Yes", model.answered.value)
            assertNull(model.answerFailure.value)
        }

    @Test
    fun an_answer_whose_reply_fails_but_whose_dialog_closed_is_answered() = modelTest {
        server.enqueue(dialogs(permission))
        model.dialogNamed("d1")
        eventually { open == listOf("d1") }

        server.enqueue(failure())
        server.enqueue(dialogs())
        model.answer(model.dialogs.value[0], "allow")
        eventually { model.answering.value == null }
        assertNull(model.answerFailure.value)
        assertEquals(emptyList<String>(), open)
        assertEquals("You chose: Yes", model.answered.value)
    }

    @Test
    fun a_retry_refused_as_answered_after_a_failure_is_the_first_answer_landing() = modelTest {
        server.enqueue(dialogs(permission))
        model.dialogNamed("d1")
        eventually { open == listOf("d1") }

        server.enqueue(failure())
        server.enqueue(dialogs(permission))
        model.answer(model.dialogs.value[0], "deny", message = "no")
        eventually { model.answerFailure.value != null && model.answering.value == null }

        // Choosing again, unlike Retry, sends another choice: the first is what landed.
        server.enqueue(refusedAnswered())
        model.answer(model.dialogs.value[0], "allow")
        eventually { open.isEmpty() && model.answering.value == null }
        assertEquals("You chose: No \u2014 \u201cno\u201d", model.answered.value)
        assertNull(model.notice.value)
        assertNull(model.answerFailure.value)
        assertEquals(4, server.requestCount)
    }

    @Test
    fun an_unsure_answer_is_answered_once_its_dialog_closes() = modelTest {
        server.enqueue(dialogs(permission))
        model.dialogNamed("d1")
        eventually { open == listOf("d1") }

        server.enqueue(failure())
        server.enqueue(failure())
        model.answer(model.dialogs.value[0], "allow")
        eventually { model.answerFailure.value != null && model.answering.value == null }
        assertEquals(true, model.answerFailure.value?.unsure)
        assertEquals(listOf("d1"), open)

        model.dialogNamed(null)
        assertNull(model.answerFailure.value)
        assertEquals("You chose: Yes", model.answered.value)
        assertEquals(setOf("d1"), model.answeredIds.value)
    }

    @Test
    fun an_answer_the_server_turned_down_is_not_taken_for_answered_when_its_dialog_closes() =
        modelTest {
            server.enqueue(dialogs(permission))
            model.dialogNamed("d1")
            eventually { open == listOf("d1") }

            server.enqueue(
                MockResponse.Builder().code(400).body("""{"error":"no such choice"}""").build()
            )
            model.answer(model.dialogs.value[0], "allow")
            eventually { model.answerFailure.value != null && model.answering.value == null }
            assertEquals(false, model.answerFailure.value?.unsure)
            assertEquals("a refusal needs no read to confirm it", 2, server.requestCount)

            model.dialogNamed(null)
            assertNull(model.answerFailure.value)
            assertNull(model.answered.value)
        }

    @Test
    fun an_answer_stays_shown_while_items_held_or_the_call_it_let_run_arrive_and_goes_with_a_new_one() =
        modelTest {
            server.enqueue(page(listOf("1"), before = null, after = "c1"))
            // Claude Code writes the call an answer allowed only once it is allowed.
            val changed =
                """{"project":"app","scope":"login","agent":"implementer",
                "items":[{"id":"1","kind":"user","text":"running"},
                {"id":"t1","kind":"tool","name":"Bash","input":"cargo publish","result":null}],
                "after":"c2"}"""
            val next =
                """{"project":"app","scope":"login","agent":"implementer",
                "items":[{"id":"2","kind":"user","text":"done"}],"after":"c3"}"""
            server.enqueue(
                stream.response("snapshot" to SNAPSHOT, later = listOf("transcript" to changed))
            )
            model.start()
            eventually { shown?.live == true }

            server.enqueue(dialogs(permission))
            model.dialogNamed("d1")
            eventually { open == listOf("d1") }
            server.enqueue(answered)
            model.answer(model.dialogs.value[0], "allow")
            eventually { model.answered.value != null }

            stream.sendLater()
            eventually { ids == listOf("1", "t1") }
            assertEquals("You chose: Yes", model.answered.value)

            server.enqueue(stream.response("snapshot" to SNAPSHOT, "transcript" to next))
            network.tryEmit(Unit)
            eventually { ids == listOf("1", "t1", "2") }
            assertNull(model.answered.value)
        }

    @Test
    fun an_answer_whose_connection_drops_before_the_reply_is_answered_once_its_dialog_closed() =
        modelTest {
            server.enqueue(dialogs(permission))
            model.dialogNamed("d1")
            eventually { open == listOf("d1") }

            server.enqueue(
                answered.newBuilder().onResponseStart(SocketEffect.CloseSocket()).build()
            )
            server.enqueue(dialogs())
            model.answer(model.dialogs.value[0], "allow")
            eventually { model.answering.value == null }
            assertNull(model.answerFailure.value)
            assertEquals("You chose: Yes", model.answered.value)
        }

    @Test
    fun a_dialog_closing_while_a_failed_answer_is_checked_leaves_no_failure() = modelTest {
        server.enqueue(dialogs(permission))
        model.dialogNamed("d1")
        eventually { open == listOf("d1") }

        server.enqueue(failure())
        server.enqueue(
            dialogs(permission).newBuilder().headersDelay(500, TimeUnit.MILLISECONDS).build()
        )
        model.answer(model.dialogs.value[0], "allow")
        eventually { server.requestCount == 3 }
        model.dialogNamed(null)
        eventually { model.answering.value == null }
        assertNull(model.answerFailure.value)
        assertEquals("You chose: Yes", model.answered.value)
    }

    @Test
    fun a_server_serving_only_its_oldest_moving_on_to_another_closed_the_one_answered() =
        modelTest {
            preList(MockResponse.Builder().body(permission).build())
            model.dialogNamed("d1")
            eventually { open == listOf("d1") }

            server.enqueue(failure())
            preList(MockResponse.Builder().body(plan).build())
            model.answer(model.dialogs.value[0], "allow")
            eventually { model.answering.value == null && server.requestCount == 5 }
            assertNull(model.answerFailure.value)
            assertEquals("You chose: Yes", model.answered.value)
        }

    @Test
    fun naming_another_held_dialog_reads_whether_a_failed_answer_landed() = modelTest {
        server.enqueue(dialogs(permission, plan))
        model.dialogNamed("d2")
        eventually { open == listOf("d1", "d2") }

        server.enqueue(failure())
        server.enqueue(dialogs(permission, plan))
        model.answer(model.dialogs.value[1], "keep-planning")
        eventually { model.answerFailure.value != null && model.answering.value == null }

        server.enqueue(dialogs(permission))
        model.dialogNamed("d1")
        eventually { open == listOf("d1") }
        assertNull(model.answerFailure.value)
        assertEquals("You chose: No", model.answered.value)
    }

    @Test
    fun a_dialog_answered_elsewhere_first_says_so_and_is_dropped_though_a_read_lists_it() =
        modelTest {
            server.enqueue(dialogs(permission))
            model.dialogNamed("d1")
            eventually { open == listOf("d1") }

            server.enqueue(
                MockResponse.Builder()
                    .code(409)
                    .body("""{"error":"the dialog is no longer up","refused":"answered"}""")
                    .build()
            )
            // The read after the refusal can race the server's closing of the dialog.
            server.enqueue(dialogs(permission))
            model.answer(model.dialogs.value[0], "allow")
            eventually {
                server.requestCount == 3 && model.answering.value == null && open.isEmpty()
            }
            assertEquals(DialogNotice("d1", "Answered elsewhere"), model.notice.value)
            assertNull(model.answered.value)

            server.enqueue(dialogs(permission, plan))
            model.dialogNamed("d2")
            eventually { server.requestCount == 4 && open == listOf("d2") }
            assertNull("a new dialog was never refused", model.notice.value)
        }

    @Test
    fun answered_elsewhere_outlasts_the_snapshot_closing_its_dialog_in_either_order() = modelTest {
        server.enqueue(dialogs(permission))
        model.dialogNamed("d1")
        eventually { open == listOf("d1") }
        server.enqueue(refusedAnswered())
        server.enqueue(dialogs())
        model.answer(model.dialogs.value[0], "allow")
        eventually { server.requestCount == 3 && model.answering.value == null }
        model.dialogNamed(null)
        assertEquals(DialogNotice("d1", "Answered elsewhere"), model.notice.value)

        server.enqueue(dialogs(plan))
        model.dialogNamed("d2")
        eventually { server.requestCount == 4 && open == listOf("d2") }
        server.enqueue(
            refusedAnswered().newBuilder().headersDelay(500, TimeUnit.MILLISECONDS).build()
        )
        server.enqueue(dialogs())
        model.answer(model.dialogs.value[0], "auto")
        eventually { server.requestCount == 5 }
        model.dialogNamed(null)
        eventually { model.answering.value == null }
        assertEquals(DialogNotice("d2", "Answered elsewhere"), model.notice.value)
    }

    @Test
    fun answered_elsewhere_with_no_dialog_up_outlasts_the_call_it_let_run_and_goes_with_a_new_item() =
        modelTest {
            server.enqueue(page(listOf("1"), before = null, after = "c1"))
            val running =
                """{"project":"app","scope":"login","agent":"implementer",
                "items":[{"id":"t1","kind":"tool","name":"Bash","input":"cargo publish","result":null}],
                "after":"c2"}"""
            val next =
                """{"project":"app","scope":"login","agent":"implementer",
                "items":[{"id":"2","kind":"assistant","text":"Published."}],"after":"c3"}"""
            server.enqueue(
                stream.response("snapshot" to SNAPSHOT, later = listOf("transcript" to running))
            )
            model.start()
            eventually { shown?.live == true }

            server.enqueue(dialogs(permission))
            model.dialogNamed("d1")
            eventually { open == listOf("d1") }
            server.enqueue(refusedAnswered())
            server.enqueue(dialogs())
            model.answer(model.dialogs.value[0], "allow")
            eventually {
                server.requestCount == 5 &&
                    model.notice.value != null &&
                    model.answering.value == null
            }
            model.dialogNamed(null)

            stream.sendLater()
            eventually { ids == listOf("1", "t1") }
            assertEquals(DialogNotice("d1", "Answered elsewhere"), model.notice.value)

            server.enqueue(stream.response("snapshot" to SNAPSHOT, "transcript" to next))
            network.tryEmit(Unit)
            eventually { ids == listOf("1", "t1", "2") }
            assertNull(model.notice.value)
        }

    @Test
    fun a_dialog_whose_hook_is_gone_is_not_taken_for_answered_elsewhere() = modelTest {
        server.enqueue(dialogs(permission))
        model.dialogNamed("d1")
        eventually { open == listOf("d1") }

        server.enqueue(
            MockResponse.Builder()
                .code(409)
                .body("""{"error":"the dialog's hook is gone","refused":"gone"}""")
                .build()
        )
        server.enqueue(dialogs())
        model.answer(model.dialogs.value[0], "allow")
        eventually { server.requestCount == 3 && open.isEmpty() }
        assertEquals(
            "The dialog can no longer be answered here; answer it at the terminal",
            model.notice.value?.text,
        )
    }

    private fun failure() =
        MockResponse.Builder().code(500).body("""{"error":"internal error"}""").build()

    @Test
    fun a_failed_read_of_the_named_dialog_says_so_and_is_tried_again() = modelTest {
        server.enqueue(failure())
        server.enqueue(dialogs(permission))
        model.dialogNamed("d1")
        eventually { model.dialogTrouble.value != null }
        assertEquals(emptyList<String>(), open)
        assertEquals(1, server.requestCount)

        advanceTimeBy(1.seconds)
        eventually { open == listOf("d1") }
        assertEquals(2, server.requestCount)
        assertNull(model.dialogTrouble.value)
    }

    @Test
    fun a_list_without_the_named_dialog_is_read_again_until_it_has_it() = modelTest {
        server.enqueue(dialogs(permission))
        server.enqueue(dialogs(permission, plan))
        model.dialogNamed("d2")
        eventually { open == listOf("d1") && model.dialogTrouble.value != null }

        advanceTimeBy(1.seconds)
        eventually { open == listOf("d1", "d2") }
        assertNull(model.dialogTrouble.value)
    }

    @Test
    fun no_dialog_named_stops_the_reads() = modelTest {
        server.enqueue(failure())
        model.dialogNamed("d1")
        eventually { model.dialogTrouble.value != null }
        model.dialogNamed(null)
        advanceTimeBy(1.minutes)
        runCurrent()
        assertEquals(1, server.requestCount)
        assertNull(model.dialogTrouble.value)
    }

    @Test
    fun naming_a_held_dialog_stops_the_reads_for_another() = modelTest {
        server.enqueue(dialogs(permission))
        model.dialogNamed("d2")
        eventually { open == listOf("d1") && model.dialogTrouble.value != null }
        model.dialogNamed("d1")
        assertNull(model.dialogTrouble.value)
        advanceTimeBy(1.minutes)
        runCurrent()
        assertEquals(1, server.requestCount)
    }

    @Test
    fun a_failed_read_after_a_refusal_is_not_retried() = modelTest {
        server.enqueue(dialogs(permission))
        model.dialogNamed("d1")
        eventually { open == listOf("d1") }

        server.enqueue(
            MockResponse.Builder()
                .code(409)
                .body("""{"error":"the dialog's hook is gone","refused":"gone"}""")
                .build()
        )
        server.enqueue(failure())
        model.answer(model.dialogs.value[0], "allow")
        eventually { server.requestCount == 3 && model.answering.value == null }
        advanceTimeBy(1.minutes)
        runCurrent()
        assertEquals(3, server.requestCount)
        assertNull(model.dialogTrouble.value)
    }

    private fun preList(vararg reads: MockResponse) {
        reads.forEach {
            server.enqueue(
                MockResponse.Builder().code(404).body("""{"error":"no such endpoint"}""").build()
            )
            server.enqueue(it)
        }
    }

    @Test
    fun a_server_without_the_list_is_read_until_it_serves_a_dialog_not_answered_here() = modelTest {
        preList(MockResponse.Builder().body(permission).build())
        model.dialogNamed("d1")
        eventually { open == listOf("d1") }
        server.enqueue(MockResponse.Builder().body("""{"answered":true}""").build())
        model.answer(model.dialogs.value[0], "allow")
        eventually { open.isEmpty() && model.answering.value == null }

        // Its oldest is still the dialog answered here until the hook lets it go.
        preList(
            MockResponse.Builder().body(permission).build(),
            MockResponse.Builder().body(plan).build(),
        )
        model.dialogNamed("d3")
        eventually { server.requestCount == 5 && model.dialogTrouble.value != null }
        advanceTimeBy(1.seconds)
        eventually { open == listOf("d2") }
        assertNull("an older server's oldest is all it serves", model.dialogTrouble.value)
        advanceTimeBy(1.minutes)
        runCurrent()
        assertEquals(7, server.requestCount)
    }

    /**
     * Serves the dialog list from `reads`, in turn, and fails everything else, so that a started
     * model's watch can't take a dialog read's reply; returns how many reads were made.
     */
    private fun routeDialogReads(vararg reads: MockResponse): AtomicInteger {
        val made = AtomicInteger()
        val queue = ConcurrentLinkedQueue(reads.toList())
        server.dispatcher =
            object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse =
                    if (request.url.encodedPath.endsWith("/dialogs")) {
                        made.incrementAndGet()
                        queue.poll() ?: failure()
                    } else MockResponse.Builder().code(503).body("{}").build()
            }
        return made
    }

    @Test
    fun a_stopped_view_stops_the_reads_and_a_started_one_reads_at_once() = modelTest {
        val reads = routeDialogReads(failure(), dialogs(permission))
        model.dialogNamed("d1")
        eventually { model.dialogTrouble.value != null }
        model.stop()
        advanceTimeBy(1.minutes)
        runCurrent()
        assertEquals(1, reads.get())

        model.start()
        eventually { open == listOf("d1") }
        assertNull(model.dialogTrouble.value)
    }

    @Test
    fun a_network_change_reads_the_named_dialog_at_once() = modelTest {
        val reads = routeDialogReads(failure(), dialogs(permission))
        model.start()
        model.dialogNamed("d1")
        eventually { model.dialogTrouble.value != null }

        network.tryEmit(Unit)
        eventually { open == listOf("d1") }
        assertEquals(2, reads.get())
    }

    @Test
    fun an_interrupt_is_sent_once_while_on_its_way_and_says_why_it_failed() = modelTest {
        val outcomes = mutableListOf<Interrupt>()
        backgroundScope.launch { model.interrupted.collect { outcomes += it } }
        server.enqueue(
            MockResponse.Builder()
                .code(409)
                .body("""{"error":"the agent isn't running","refused":"dead"}""")
                .build()
        )

        model.interrupt()
        model.interrupt()
        assertEquals(true, model.interrupting.value)
        eventually { outcomes.isNotEmpty() }

        assertEquals(listOf(Interrupt.Failed("the agent isn't running")), outcomes)
        assertEquals(false, model.interrupting.value)
        assertEquals(1, server.requestCount)
    }

    @Test
    fun an_interrupt_says_whether_the_agent_stopped() = modelTest {
        val outcomes = mutableListOf<Interrupt>()
        backgroundScope.launch { model.interrupted.collect { outcomes += it } }
        server.enqueue(MockResponse.Builder().body("""{"stopped":true}""").build())
        server.enqueue(MockResponse.Builder().body("""{"stopped":false}""").build())
        server.enqueue(MockResponse.Builder().body("{}").build())

        repeat(3) { n ->
            model.interrupt()
            eventually { outcomes.size > n }
        }

        assertEquals(listOf(Interrupt.Stopped, Interrupt.Running, Interrupt.Sent), outcomes)
        assertEquals(
            "/v1/agents/app/login/implementer/interrupt",
            server.takeRequest().url.encodedPath,
        )
    }

    @Test
    fun an_unreachable_server_is_named_not_its_socket_error() = modelTest {
        val outcomes = mutableListOf<Interrupt>()
        backgroundScope.launch { model.interrupted.collect { outcomes += it } }
        server.close()

        model.interrupt()
        eventually { outcomes.isNotEmpty() }

        assertEquals(listOf(Interrupt.Failed("pm serve unreachable")), outcomes)
    }

    @Test
    fun the_reader_holds_one_whole_output_at_a_time() = modelTest {
        server.enqueue(MockResponse.Builder().body("first output").build())
        server.enqueue(MockResponse.Builder().body("second output").build())

        model.readWhole("r1")
        eventually { model.whole.value?.body is ReaderBody.Shown }
        model.readWhole("r1")
        model.readWhole("r2")
        eventually { (model.whole.value?.body as? ReaderBody.Shown)?.text == "second output" }

        assertEquals("r2", model.whole.value?.ref)
        assertEquals(2, server.requestCount)
        model.closeWhole()
        assertNull(model.whole.value)
    }
}

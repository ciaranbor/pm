package dev.pm.app.ui

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pm.app.api.OpenDialogs
import dev.pm.app.api.PmClient
import dev.pm.app.api.PmError
import dev.pm.app.api.mayHaveLanded
import dev.pm.app.api.reason
import dev.pm.app.data.Backoff
import dev.pm.app.model.Conversation
import dev.pm.app.model.Dialog
import dev.pm.app.model.DialogAnswer
import dev.pm.app.model.Item
import dev.pm.app.model.TranscriptEvent
import dev.pm.app.model.Transcripts
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.serialization.json.Json

/** What the chat tab shows. */
sealed interface ChatState {
    data object Loading : ChatState

    data class Shown(val conversation: Conversation, val live: Boolean) : ChatState

    /** The server doesn't serve transcripts; `advice` says which side to update. */
    data class Unsupported(val advice: String) : ChatState

    data class Failed(val reason: String) : ChatState
}

/** A tool's whole output, by its result's `full` reference, as far as it has been read. */
data class WholeOutput(val ref: String, val body: ReaderBody)

/** Text the user sent the agent, and how far it got. */
sealed interface Outbox {
    val text: String

    data class Sending(override val text: String) : Outbox

    /** The agent is mid-turn: its harness holds the text until a step ends. */
    data class Queued(override val text: String) : Outbox

    /** Submitted, but not seen in the conversation yet. */
    data class Sent(override val text: String) : Outbox

    /** In the conversation. */
    data class Seen(override val text: String) : Outbox

    data class Failed(override val text: String, val reason: String) : Outbox
}

/** How an interrupt went. */
sealed interface Interrupt {
    /** The agent was seen to stop. */
    data object Stopped : Interrupt

    /** The keys were pressed, but the agent was still running a while after. */
    data object Running : Interrupt

    /** The keys were pressed; the server predates saying whether the agent stopped. */
    data object Sent : Interrupt

    data class Failed(val reason: String) : Interrupt
}

/** Why an answer to the dialog `id` was refused. */
data class DialogNotice(val id: String, val text: String)

/** An answer on its way: to the dialog `id`, with the choice pressed. */
data class Answering(val id: String, val choice: String)

/**
 * Why an answer couldn't be seen to land; each failure is a new one, though its words repeat.
 * `unsure` when the server couldn't be asked whether it landed.
 */
class AnswerFailure(val reason: String, val unsure: Boolean)

/**
 * An answer that didn't come back answered, and what it said, until its dialog closes. Unless the
 * server's reply refused it, it `mayHaveLanded`: a reply slower than the timeout still applies.
 */
private data class Unconfirmed(
    val answer: DialogAnswer,
    val said: String,
    val mayHaveLanded: Boolean,
)

/**
 * One agent's conversation, kept current while its view is open: the latest page, then a watched
 * event stream from where that page ended, reopened with backoff, and at once when `networkChanges`
 * emits.
 */
class AgentModel(
    private val client: PmClient,
    private val project: String,
    private val scope: String,
    private val agent: String,
    private val networkChanges: Flow<Unit> = emptyFlow(),
) : ViewModel() {
    private val _chat = MutableStateFlow<ChatState>(ChatState.Loading)
    val chat: StateFlow<ChatState> = _chat.asStateFlow()

    /** The agent's dialogs that can be answered here, oldest first. */
    private val _dialogs = MutableStateFlow<List<Dialog>>(emptyList())
    val dialogs: StateFlow<List<Dialog>> = _dialogs.asStateFlow()

    private val _answering = MutableStateFlow<Answering?>(null)
    val answering: StateFlow<Answering?> = _answering.asStateFlow()

    /**
     * What the user last answered, until the conversation moves on past it: an item not held
     * before, other than a call still running. Claude Code writes a call that needed permission
     * only once it is allowed, so the call an answer let run arrives new.
     */
    private val _answered = MutableStateFlow<String?>(null)
    val answered: StateFlow<String?> = _answered.asStateFlow()

    /**
     * Why the last answer couldn't be seen to land, until it is seen to, its dialog closes, or
     * another answer is sent; [retryAnswer] sends it again.
     */
    private val _answerFailure = MutableStateFlow<AnswerFailure?>(null)
    val answerFailure: StateFlow<AnswerFailure?> = _answerFailure.asStateFlow()

    private var unconfirmed: Unconfirmed? = null

    /**
     * Dialogs answered, here or elsewhere as a refusal said: a read racing the answer may still
     * list them, and the snapshot may still name one as the agent's until its harness moves on.
     */
    private val _answeredIds = MutableStateFlow<Set<String>>(emptySet())
    val answeredIds: StateFlow<Set<String>> = _answeredIds.asStateFlow()

    private val _outbox = MutableStateFlow<Outbox?>(null)
    val outbox: StateFlow<Outbox?> = _outbox.asStateFlow()

    /** An interrupt is on its way. */
    private val _interrupting = MutableStateFlow(false)
    val interrupting: StateFlow<Boolean> = _interrupting.asStateFlow()

    private val _interrupted = Channel<Interrupt>(Channel.BUFFERED)

    /** How each interrupt went, once. */
    val interrupted: Flow<Interrupt> = _interrupted.receiveAsFlow()

    /**
     * Why the last answer was refused; cleared by the next, by another dialog opening, or, with
     * none up, as [answered] is. The refusal and the snapshot closing its dialog arrive in either
     * order.
     */
    private val _notice = MutableStateFlow<DialogNotice?>(null)
    val notice: StateFlow<DialogNotice?> = _notice.asStateFlow()

    /** Why the dialog the snapshot names isn't held yet, while it is read again. */
    private val _dialogTrouble = MutableStateFlow<String?>(null)
    val dialogTrouble: StateFlow<String?> = _dialogTrouble.asStateFlow()

    /** The dialog the snapshot names. */
    private var named: String? = null

    /** The reads for [named] haven't finished; [start] and a network change begin them again. */
    private var unsettled = false

    /**
     * Items that arrived since the last send began: only these can be what was sent. A page read,
     * or a reset, of a conversation that already held items may hold the same words said before
     * ("yes").
     */
    private val arrivedSinceSend = mutableListOf<Item>()

    /**
     * The whole output the reader shows, one at a time: outputs can run to megabytes, so reading
     * another replaces it, and [closeWhole] lets it go.
     */
    private val _whole = MutableStateFlow<WholeOutput?>(null)
    val whole: StateFlow<WholeOutput?> = _whole.asStateFlow()
    private var readingWhole: Job? = null

    private var watching: Job? = null
    private val backoff = Backoff()
    private var reconnecting: Job? = null
    private var fetchingDialogs: Job? = null
    private val dialogBackoff = Backoff(first = 1.seconds, max = 15.seconds)
    private var paging = false

    private val conversation
        get() = (_chat.value as? ChatState.Shown)?.conversation

    /** Follow the conversation until [stop]. */
    fun start() {
        if (watching?.isActive != true) watching = viewModelScope.launch { follow() }
        if (reconnecting?.isActive != true) {
            reconnecting = viewModelScope.launch {
                networkChanges.collect {
                    watching?.cancel()
                    watching = viewModelScope.launch { follow() }
                    if (unsettled) fetchDialogs()
                }
            }
        }
        if (unsettled && fetchingDialogs?.isActive != true) fetchDialogs()
    }

    private suspend fun follow() {
        while (true) {
            try {
                val held = conversation
                var unstarted = false
                if (held == null || held.after == null) {
                    val page =
                        try {
                            client.transcript(project, scope, agent)
                        } catch (e: PmError.NoConversation) {
                            null
                        }
                    unstarted = page == null
                    val conversation =
                        if (page == null) Conversation()
                        else
                            Conversation()
                                .replacedBy(Transcripts.items(page.items), page.before, page.after)
                    _chat.value = ChatState.Shown(conversation, live = false)
                    if (held != null && held.items.isEmpty()) arrived(conversation.items)
                }
                watch(unstarted)
            } catch (e: CancellationException) {
                throw e
            } catch (e: PmError.Unsupported) {
                _chat.value = ChatState.Unsupported(e.advice("see the conversation"))
                return
            } catch (e: Exception) {
                val shown = _chat.value
                _chat.value =
                    if (shown is ChatState.Shown) shown.copy(live = false)
                    else ChatState.Failed(e.message ?: e.javaClass.simpleName)
            }
            delay(backoff.next())
        }
    }

    /**
     * Follow the watched stream. With `unstarted` (the page read found no conversation), the
     * session may have started between that read and the watch's first, which then sends no reset:
     * once the stream's opening snapshot shows the watch has read, the page is read again.
     */
    private suspend fun watch(unstarted: Boolean) {
        val after = conversation?.after
        var recheck = unstarted
        client.events(watch = "$project/$scope/$agent", after = after).collect { event ->
            val shown = _chat.value as? ChatState.Shown ?: return@collect
            if (event.name != "transcript") {
                if (!shown.live) {
                    _chat.value = shown.copy(live = true)
                    backoff.reset()
                }
                if (recheck) {
                    recheck = false
                    viewModelScope.launch { recheckStarted() }
                }
                return@collect
            }
            val update =
                runCatching { json.decodeFromString(TranscriptEvent.serializer(), event.data) }
                    .getOrNull() ?: return@collect
            if (update.project != project || update.scope != scope || update.agent != agent)
                return@collect
            val items = Transcripts.items(update.items)
            val next =
                if (update.reset) {
                    Conversation().replacedBy(items, update.before, update.after)
                } else {
                    shown.conversation.appended(items, update.after)
                }
            _chat.value = ChatState.Shown(next, live = true)
            if (!update.reset || shown.conversation.items.isEmpty()) arrived(items)
            if (_answered.value != null || (_notice.value != null && named == null)) {
                val held = shown.conversation.items.mapTo(HashSet()) { it.id }
                if (items.any { it.id !in held && !(it is Item.Tool && it.result == null) }) {
                    _answered.value = null
                    if (named == null) _notice.value = null
                }
            }
        }
    }

    /** Type `text` into the agent; [outbox] follows it until it is seen in the conversation. */
    fun send(text: String) {
        if (_outbox.value is Outbox.Sending) return
        arrivedSinceSend.clear()
        _outbox.value = Outbox.Sending(text)
        viewModelScope.launch {
            _outbox.value =
                try {
                    val delivered = client.sendText(project, scope, agent, text)
                    when {
                        delivered.queued -> Outbox.Queued(text)
                        delivered.confirmed == true -> Outbox.Seen(text)
                        else -> Outbox.Sent(text)
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    Outbox.Failed(text, e.reason())
                }
            seen()
        }
    }

    /**
     * `items` came after the conversation was last known: appended by the stream, or the first of a
     * conversation known to be empty, which a reset or a page read again brings whole.
     */
    private fun arrived(items: List<Item>) {
        arrivedSinceSend += items
        seen()
    }

    /** Mark what was sent seen once the stream has brought it since the send. */
    private fun seen() {
        val waiting = _outbox.value
        if (waiting !is Outbox.Queued && waiting !is Outbox.Sent) return
        val want = waiting.text.trim()
        if (arrivedSinceSend.any { it is Item.User && it.text.trim() == want }) {
            _outbox.value = Outbox.Seen(waiting.text)
        }
    }

    /** Send a failed text again. */
    fun retrySend() {
        val failed = _outbox.value as? Outbox.Failed ?: return
        send(failed.text)
    }

    /** Forget a failed or finished send. */
    fun dismissOutbox() {
        if (_outbox.value !is Outbox.Sending) _outbox.value = null
    }

    fun interrupt() {
        if (_interrupting.value) return
        _interrupting.value = true
        viewModelScope.launch {
            val outcome =
                try {
                    when (client.interrupt(project, scope, agent)) {
                        true -> Interrupt.Stopped
                        false -> Interrupt.Running
                        null -> Interrupt.Sent
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    Interrupt.Failed(e.reason())
                } finally {
                    _interrupting.value = false
                }
            _interrupted.send(outcome)
        }
    }

    /**
     * The snapshot names the agent's latest answerable dialog by `id`, null for none: read the list
     * again when it is one not held, and keep reading it, with backoff, until it holds that dialog.
     */
    fun dialogNamed(id: String?) {
        named = id
        if (id == null) {
            unconfirmed?.let(::closedOn)
            settleDialogs()
            _dialogs.value = emptyList()
            return
        }
        val held = _dialogs.value.any { it.id == id } || id in _answeredIds.value
        // Another dialog named may mean the one an answer failed on closed: the read says.
        if (held && unconfirmed == null) {
            settleDialogs()
            return
        }
        _notice.value = null
        _dialogTrouble.value = null
        fetchDialogs()
    }

    /**
     * Read the list until it holds the dialog [named], or that dialog was answered or refused here.
     * A server that serves only its oldest dialog is read until it serves one not answered here.
     */
    private fun fetchDialogs() {
        fetchingDialogs?.cancel()
        dialogBackoff.reset()
        unsettled = true
        fetchingDialogs = viewModelScope.launch {
            while (true) {
                val why =
                    try {
                        val open = client.openDialogs(project, scope, agent)
                        unconfirmed?.let { if (closed(it.answer.id, open)) closedOn(it) }
                        _dialogs.value = open.dialogs.filter { it.id !in _answeredIds.value }
                        if (!open.whole && _dialogs.value.isNotEmpty()) break
                        "the server doesn't list it"
                    } catch (e: CancellationException) {
                        throw e
                    } catch (e: Exception) {
                        _dialogs.value = emptyList()
                        e.reason()
                    }
                if (!wantsNamed()) break
                _dialogTrouble.value = "Couldn't load the dialog: $why. Retrying…"
                delay(dialogBackoff.next())
            }
            unsettled = false
            _dialogTrouble.value = null
        }
    }

    private fun settleDialogs() {
        fetchingDialogs?.cancel()
        fetchingDialogs = null
        unsettled = false
        _dialogTrouble.value = null
    }

    private fun wantsNamed(): Boolean {
        val id = named ?: return false
        return _dialogs.value.none { it.id == id } &&
            id !in _answeredIds.value &&
            _notice.value?.id != id
    }

    /**
     * Answer `dialog` with `choice`, the `answers` to its questions, and a `message` for the agent.
     * One refused (answered at the terminal first, or its hook gone) says why, and the list is read
     * again; one that didn't reach the server can be retried.
     */
    fun answer(
        dialog: Dialog,
        choice: String,
        answers: Map<String, List<String>> = emptyMap(),
        message: String? = null,
    ) {
        val sent = DialogAnswer(dialog.id, choice, answers, message?.takeIf { it.isNotBlank() })
        post(sent, answeredText(dialog, sent))
    }

    /** Send the answer that last failed to land again, if its dialog is still up. */
    fun retryAnswer() {
        val failed = unconfirmed ?: return
        if (_dialogs.value.none { it.id == failed.answer.id }) return
        post(failed.answer, failed.said)
    }

    private fun post(sent: DialogAnswer, said: String) {
        if (_answering.value != null) return
        _answering.value = Answering(sent.id, sent.choice)
        _notice.value = null
        _answerFailure.value = null
        viewModelScope.launch {
            try {
                client.answerDialog(project, scope, agent, sent)
                landed(sent.id, said)
            } catch (e: CancellationException) {
                throw e
            } catch (e: PmError.Refused) {
                val earlier = unconfirmed?.takeIf { it.answer.id == sent.id }
                if (e.code == "answered" && earlier?.mayHaveLanded == true) {
                    landed(sent.id, earlier.said)
                    return@launch
                }
                if (earlier != null) unconfirmed = null
                val text =
                    when (e.code) {
                        "answered" -> "Answered elsewhere"
                        "gone" ->
                            "The dialog can no longer be answered here; answer it at the terminal"
                        else -> e.message ?: e.code
                    }
                _notice.value = DialogNotice(sent.id, text)
                if (e.code == "answered") {
                    _answeredIds.value += sent.id
                    _dialogs.value = _dialogs.value.filter { it.id != sent.id }
                }
                fetchDialogs()
            } catch (e: Exception) {
                val mayHaveLanded = e.mayHaveLanded()
                val earlier = unconfirmed?.takeIf { it.answer.id == sent.id && it.mayHaveLanded }
                val attempt = earlier ?: Unconfirmed(sent, said, mayHaveLanded)
                unconfirmed = attempt
                if (named == null) return@launch closedOn(attempt)
                val open =
                    if (!mayHaveLanded) null
                    else
                        try {
                            client.openDialogs(project, scope, agent)
                        } catch (e: CancellationException) {
                            throw e
                        } catch (_: Exception) {
                            null
                        }
                if (unconfirmed !== attempt) return@launch
                if (open != null && closed(sent.id, open)) return@launch closedOn(attempt)
                _answerFailure.value =
                    AnswerFailure(e.reason(), unsure = mayHaveLanded && open == null)
            } finally {
                _answering.value = null
            }
        }
    }

    /**
     * The dialog `id` is no longer up, by `open`: a server serving only its oldest served it when
     * it was shown, so serving another says it closed too.
     */
    private fun closed(id: String, open: OpenDialogs): Boolean = open.dialogs.none { it.id == id }

    private fun closedOn(failed: Unconfirmed) {
        if (failed.mayHaveLanded) return landed(failed.answer.id, failed.said)
        unconfirmed = null
        _answerFailure.value = null
    }

    private fun landed(id: String, said: String) {
        if (unconfirmed?.answer?.id == id) unconfirmed = null
        _answerFailure.value = null
        _answeredIds.value += id
        _dialogs.value = _dialogs.value.filter { it.id != id }
        _answered.value = said
    }

    private suspend fun recheckStarted() {
        val page =
            try {
                client.transcript(project, scope, agent)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                return
            }
        val shown = _chat.value as? ChatState.Shown ?: return
        if (shown.conversation.after != null) return
        val read = Conversation().replacedBy(Transcripts.items(page.items), page.before, page.after)
        _chat.value = shown.copy(conversation = read.appended(shown.conversation.items, page.after))
        arrived(read.items)
    }

    fun stop() {
        fetchingDialogs?.cancel()
        fetchingDialogs = null
        watching?.cancel()
        watching = null
        reconnecting?.cancel()
        reconnecting = null
    }

    /** Read the whole output `ref` names into [whole], unless it is held or being read. */
    fun readWhole(ref: String) {
        val held = _whole.value
        if (held?.ref == ref && held.body !is ReaderBody.Failed) return
        readingWhole?.cancel()
        _whole.value = WholeOutput(ref, ReaderBody.Loading)
        readingWhole = viewModelScope.launch {
            val body =
                try {
                    ReaderBody.Shown(client.toolResult(project, scope, agent, ref))
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    ReaderBody.Failed(e.message ?: e.javaClass.simpleName) { readWhole(ref) }
                }
            _whole.value = WholeOutput(ref, body)
        }
    }

    fun closeWhole() {
        readingWhole?.cancel()
        _whole.value = null
    }

    /** Page the conversation back from its oldest item held. */
    fun older() {
        val held = conversation ?: return
        val before = held.before ?: return
        if (paging) return
        paging = true
        viewModelScope.launch {
            pageBack(before)
            paging = false
        }
    }

    /**
     * Prepend older pages from `before` until one adds an item or the conversation's start is
     * reached: a page can come back short, even empty, with older ones left.
     */
    private suspend fun pageBack(before: String) {
        var cursor = before
        repeat(MAX_EMPTY_PAGES) {
            val page =
                runCatching { client.transcript(project, scope, agent, cursor) }.getOrNull()
                    ?: return
            val shown = _chat.value as? ChatState.Shown ?: return
            if (shown.conversation.before != cursor) return
            val next = shown.conversation.prepended(Transcripts.items(page.items), page.before)
            _chat.value = shown.copy(conversation = next)
            if (next.items.size > shown.conversation.items.size) return
            cursor = page.before ?: return
        }
    }

    override fun onCleared() {
        stop()
    }

    private companion object {
        const val MAX_EMPTY_PAGES = 20
        val json = Json { ignoreUnknownKeys = true }
    }
}

/**
 * What the user said to `dialog` with `answer`, in a line: the answers to its questions, else the
 * choice's label, and any message.
 */
internal fun answeredText(dialog: Dialog, answer: DialogAnswer): String {
    if (answer.choice == Dialog.ANSWER) {
        return "You answered: " + answer.answers.values.flatten().joinToString(", ")
    }
    val label = dialog.choices.find { it.id == answer.choice }?.label ?: answer.choice
    return "You chose: $label" + (answer.message?.let { " \u2014 \u201c$it\u201d" } ?: "")
}

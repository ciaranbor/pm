package dev.pm.app.ui

import androidx.activity.ComponentActivity
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SheetValue
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.doubleClick
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.pinch
import androidx.compose.ui.test.swipeDown
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
class TerminalTest {
    @get:Rule val compose = createAndroidComposeRule<ComponentActivity>()

    /** The drawn screen's width in pixels, unclipped by the view, which holds the given text. */
    private fun gridWidth(text: String): Float =
        compose
            .onNode(SemanticsMatcher.expectValue(SemanticsProperties.Text, listOf(text.asText())))
            .fetchSemanticsNode()
            .size
            .width
            .toFloat()

    private fun String.asText() = androidx.compose.ui.text.AnnotatedString(this)

    /** At a phone's density, not the 1× that screenshots render at. */
    @Test
    @Config(qualifiers = "w360dp-h640dp-440dpi")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun an_80_column_pane_fits_the_width_and_a_wide_character_takes_two_cells() {
        val ascii = "a".repeat(80)
        var text by mutableStateOf(ascii)
        compose.setContent { PmTheme { TerminalView(listOf(text)) } }
        val screen = compose.onRoot().fetchSemanticsNode().size.width
        val fitted = gridWidth(ascii)
        assertTrue("$fitted fills $screen", fitted <= screen && fitted > screen * 0.95f)

        val wide = "字".repeat(30) + "🙂".repeat(10)
        text = wide
        assertEquals(fitted, gridWidth(wide), 2f)
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-440dpi")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun pinching_or_a_double_tap_zooms_from_the_fit_and_never_below_it() {
        val ascii = "a".repeat(80)
        compose.setContent { PmTheme { TerminalView(listOf(ascii)) } }
        val fitted = gridWidth(ascii)
        val view = compose.onRoot()
        fun pinch(from: Float, to: Float) = view.performTouchInput {
            pinch(
                center - Offset(from, 0f),
                center - Offset(to, 0f),
                center + Offset(from, 0f),
                center + Offset(to, 0f),
            )
        }

        pinch(50f, 200f)
        assertTrue("${gridWidth(ascii)} grew past $fitted", gridWidth(ascii) > fitted * 1.5f)

        pinch(300f, 20f)
        pinch(300f, 20f)
        assertEquals(fitted, gridWidth(ascii), 2f)

        view.performTouchInput { doubleClick(center) }
        assertTrue("double tap zooms in", gridWidth(ascii) > fitted * 1.2f)
        view.performTouchInput { doubleClick(center) }
        assertEquals(fitted, gridWidth(ascii), 2f)
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-440dpi")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun a_double_tap_zooms_about_the_tapped_point() {
        val rows = List(100) { "%03d ".format(it) + "x".repeat(76) }
        compose.setContent { PmTheme { TerminalView(rows) } }
        val grid =
            compose.onNode(
                SemanticsMatcher.expectValue(
                    SemanticsProperties.Text,
                    listOf(rows.joinToString("\n").asText()),
                )
            )
        val view = compose.onRoot().fetchSemanticsNode().size
        val tap = Offset(view.width * 0.75f, view.height * 0.4f)
        val padding = with(compose.density) { Spacing.s.toPx() }
        /** Where the tapped point is on the grid, as a fraction of its width and height. */
        fun under(): Offset {
            val node = grid.fetchSemanticsNode()
            val at = tap - node.positionInRoot - Offset(padding, padding)
            return Offset(
                at.x / (node.size.width - 2 * padding),
                at.y / (node.size.height - 2 * padding),
            )
        }
        val before = under()
        val width = grid.fetchSemanticsNode().size.width

        compose.onRoot().performTouchInput { doubleClick(tap) }
        compose.waitForIdle()

        assertTrue("zoomed in", grid.fetchSemanticsNode().size.width > width * 1.2f)
        val after = under()
        assertEquals("column under the tap", before.x * 80, after.x * 80, 1.5f)
        assertEquals("row under the tap", before.y * 100, after.y * 100, 1.5f)
    }

    /**
     * A pinch about `at` spread over frames, as fingers move: the fingers part from `from` to `to`
     * apart, hold still, then one lifts and the other drifts a little before it lifts too.
     */
    private fun pinchAbout(at: Offset, from: Float, to: Float) =
        compose.onRoot().performTouchInput {
            down(0, at - Offset(from / 2, 0f))
            down(1, at + Offset(from / 2, 0f))
            val steps = 12
            for (i in 1..steps) {
                val apart = from + (to - from) * i / steps
                updatePointerTo(0, at - Offset(apart / 2, 0f))
                updatePointerTo(1, at + Offset(apart / 2, 0f))
                move()
            }
            move()
            up(1)
            repeat(4) { moveBy(0, Offset(-15f, -15f)) }
            up(0)
        }

    /** Where `at` is on the drawn screen of `rows`, in columns and rows. */
    private fun cellUnder(rows: List<String>, at: Offset): Offset {
        val node =
            compose
                .onNode(
                    SemanticsMatcher.expectValue(
                        SemanticsProperties.Text,
                        listOf(rows.joinToString("\n").asText()),
                    )
                )
                .fetchSemanticsNode()
        val padding = with(compose.density) { Spacing.s.toPx() }
        val on = at - node.positionInRoot - Offset(padding, padding)
        val columns = rows.maxOf { it.length }
        return Offset(
            on.x / (node.size.width - 2 * padding) * columns,
            on.y / (node.size.height - 2 * padding) * rows.size,
        )
    }

    private fun aPinchKeepsTheCellUnderTheFingers(scrolledRight: Boolean = false) {
        val rows = List(100) { "%03d ".format(it) + "x".repeat(76) }
        compose.setContent { PmTheme { TerminalView(rows) } }
        val view = compose.onRoot().fetchSemanticsNode().size
        val at = Offset(view.width * 0.4f, view.height * 0.6f)
        if (scrolledRight) {
            compose.onRoot().performTouchInput { doubleClick(Offset(view.width * 0.9f, at.y)) }
            compose.waitForIdle()
        }
        val before = cellUnder(rows, at)

        pinchAbout(at, 100f, 400f)
        compose.waitForIdle()

        val after = cellUnder(rows, at)
        assertEquals("column under the fingers", before.x, after.x, 1f)
        assertEquals("row under the fingers", before.y, after.y, 1f)
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-440dpi")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun a_pinch_from_the_bottom_keeps_the_cell_under_the_fingers() {
        aPinchKeepsTheCellUnderTheFingers()
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-440dpi")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun the_screen_stays_put_under_a_pinch_and_follows_the_bottom_once_it_ends() {
        var rows by mutableStateOf(List(100) { "%03d ".format(it) + "x".repeat(76) })
        compose.setContent { PmTheme { TerminalView(rows) } }
        val view = compose.onRoot().fetchSemanticsNode().size
        val at = Offset(view.width * 0.5f, view.height * 0.5f)
        val root = compose.onRoot()
        root.performTouchInput {
            down(0, at - Offset(100f, 0f))
            down(1, at + Offset(100f, 0f))
            move()
        }
        compose.waitForIdle()
        val before = cellUnder(rows, at)

        rows = rows + List(20) { "%03d ".format(100 + it) + "y".repeat(76) }
        compose.waitForIdle()
        assertEquals("row under the fingers", before.y, cellUnder(rows, at).y, 1f)

        root.performTouchInput {
            up(1)
            up(0)
        }
        compose.waitForIdle()
        assertEquals("row under the fingers", before.y + 20, cellUnder(rows, at).y, 1f)
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-440dpi")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun a_pinch_scrolled_right_keeps_the_cell_under_the_fingers() {
        aPinchKeepsTheCellUnderTheFingers(scrolledRight = true)
    }

    @Test
    fun the_screen_drops_the_blank_rows_below_it_and_collapses_those_between() {
        assertEquals(
            listOf("menu", "", "> 1. Yes", "", "input"),
            screenRows("menu\n   \n\n> 1. Yes   \n\n\n\ninput\n\n  \n"),
        )
    }

    @Test
    fun cells_place_wide_characters_on_two_columns_and_marks_on_none() {
        assertEquals(
            listOf(Cell(0, "a", 1), Cell(1, "字", 2), Cell(3, "é", 1), Cell(4, "🙂", 2)),
            cells("a字é🙂"),
        )
        assertEquals(6, columns("a字é🙂"))
    }

    @Test
    fun a_link_the_pane_wrapped_is_joined_and_a_box_border_left_out() {
        val rows =
            listOf(
                "╭──────────────────────────╮",
                "│ Use the url below:       │",
                "│ https://claude.ai/oauth/a│",
                "│ uthorize?code=true&state=│",
                "│ abc123                   │",
                "│ Paste code here >        │",
                "╰──────────────────────────╯",
                "See https://example.com/docs. and https://pm.dev/x",
                "next words",
                "─".repeat(60),
            )
        assertEquals(
            listOf(
                "https://claude.ai/oauth/authorize?code=true&state=abc123",
                "https://example.com/docs",
                "https://pm.dev/x",
            ),
            screenLinks(rows),
        )
    }

    @Test
    fun a_link_ending_inside_a_box_as_wide_as_the_screen_stops_there() {
        val rows =
            listOf(
                "╭──────────────────────────╮",
                "│ https://claude.ai/oauth/a│",
                "│ uthorize?code=abc123     │",
                "│ Paste code here >        │",
                "╰──────────────────────────╯",
            )
        assertEquals(listOf("https://claude.ai/oauth/authorize?code=abc123"), screenLinks(rows))
    }

    @Test
    fun a_link_whose_scheme_the_wrap_splits_is_found_whole() {
        val link = "https://example.com/" + "z".repeat(30)
        val rows = listOf("Open this: " + "x".repeat(61) + " https:/", "/" + link.drop(8) + " now")
        assertEquals(listOf(link), screenLinks(rows + "─".repeat(80)))
    }

    @Test
    fun a_wrapped_link_ends_where_its_last_row_goes_on_in_words() {
        val link = "https://example.com/path?one=" + "1234567890".repeat(10)
        val other = "https://pm.dev/" + "y".repeat(20)
        val text = "⏺ $link and $other too"
        val rows = listOf(text.take(79)) + text.drop(79).chunked(77).map { "  $it" }
        assertEquals(
            listOf(link, "https://pm.dev/" + "y".repeat(20)),
            screenLinks(rows + "─".repeat(80)),
        )
    }

    @OptIn(ExperimentalMaterial3Api::class)
    @Test
    fun a_drag_down_on_the_screen_leaves_the_sheet_open() {
        var open by mutableStateOf(true)
        compose.setContent {
            PmTheme {
                if (open) {
                    ModalBottomSheet(
                        onDismissRequest = { open = false },
                        sheetState =
                            rememberBottomSheetState(
                                SheetValue.Hidden,
                                enabledValues = setOf(SheetValue.Hidden, SheetValue.Expanded),
                            ),
                    ) {
                        ScreenPanel("❯ 1. Yes", null, emptyList(), press = {}, type = { true })
                    }
                }
            }
        }
        val screen =
            compose.onNode(
                SemanticsMatcher.expectValue(SemanticsProperties.Text, listOf("❯ 1. Yes".asText()))
            )
        screen.performTouchInput { swipeDown(durationMillis = 300) }
        compose.waitForIdle()
        assertTrue("the sheet closed", open)
        screen.assertIsDisplayed()
    }

    private fun panel(pressed: MutableList<String>) = compose.setContent {
        PmTheme {
            ScreenPanel("❯ 1. Yes", null, emptyList(), press = { pressed += it }, type = { true })
        }
    }

    @Test
    fun ctrl_holds_for_the_next_key_on_a_tap_and_until_tapped_again_on_a_long_press() {
        val pressed = mutableListOf<String>()
        panel(pressed)
        val ctrl = compose.onNodeWithContentDescription("Control")
        val up = compose.onNodeWithContentDescription("Up")

        ctrl.performClick()
        up.performClick()
        up.performClick()
        ctrl.performClick()
        compose.onNodeWithContentDescription("Escape").performClick()
        up.performClick()
        assertEquals(listOf("C-Up", "Up", "Escape", "Up"), pressed)

        pressed.clear()
        ctrl.performTouchInput { longClick() }
        compose.onNodeWithText("Ctrl + a letter").performTextInput("r")
        up.performClick()
        ctrl.performClick()
        up.performClick()
        assertEquals(listOf("C-r", "C-Up", "Up"), pressed)
    }

    @Test
    fun a_pasted_line_break_is_typed_as_a_space() {
        val typed = mutableListOf<String>()
        compose.setContent {
            PmTheme {
                ScreenPanel(
                    "❯",
                    null,
                    emptyList(),
                    press = {},
                    type = {
                        typed += it
                        true
                    },
                )
            }
        }
        compose.onNodeWithText("Type at the terminal").performTextInput("git log\n  --oneline")
        compose.onNodeWithContentDescription("Type").performClick()
        compose.waitForIdle()
        assertEquals(listOf("git log --oneline"), typed)
    }

    @Test
    fun digits_sit_behind_123_on_the_one_row_of_keys() {
        val pressed = mutableListOf<String>()
        panel(pressed)
        compose.onNodeWithContentDescription("1").assertDoesNotExist()
        val row = compose.onNodeWithContentDescription("Escape").getBoundsInRoot().top
        assertEquals(row, compose.onNodeWithContentDescription("Enter").getBoundsInRoot().top)

        compose.onNodeWithContentDescription("Digits").performClick()
        compose.onNodeWithContentDescription("1").assertIsDisplayed().performClick()
        assertEquals(row, compose.onNodeWithContentDescription("1").getBoundsInRoot().top)
        assertEquals(listOf("1"), pressed)
    }
}

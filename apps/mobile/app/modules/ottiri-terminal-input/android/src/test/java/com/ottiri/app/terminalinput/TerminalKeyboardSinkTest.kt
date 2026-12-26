package com.ottiri.app.terminalinput

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.text.InputType
import android.view.KeyEvent
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [24, 35], manifest = Config.NONE)
class TerminalKeyboardSinkTest {
  private val input = mutableListOf<Pair<String, String?>>()
  private val focus = mutableListOf<Boolean>()
  private lateinit var activity: Activity
  private lateinit var sink: TerminalKeyboardSink

  @Before
  fun attachSink() {
    val controller = Robolectric.buildActivity(Activity::class.java).create()
    activity = controller.get()
    sink = TerminalKeyboardSink(activity, { kind, text -> input.add(kind to text) }, { focus.add(it) })
    activity.setContentView(sink)
    controller.start().resume().visible().windowFocusChanged(true)
  }

  private fun openConnection(info: EditorInfo = EditorInfo()): InputConnection {
    sink.setInputActive(true)
    sink.focusInput()
    assertTrue(sink.isFocused)
    return checkNotNull(sink.onCreateInputConnection(info))
  }

  @Test
  fun onlyCommittedTextIsEmittedAndNoTypedHistoryIsKept() {
    val info = EditorInfo()
    val connection = openConnection(info)
    assertTrue(info.inputType and InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS != 0)
    assertTrue(info.imeOptions and EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING != 0)
    assertTrue(connection.setComposingText("n", 1))
    assertTrue(connection.setComposingText("ni", 1))
    assertTrue(input.isEmpty())
    assertTrue(connection.commitText("你🙂", 1))
    assertTrue(connection.finishComposingText())
    assertEquals(listOf("text" to "你🙂"), input)
    assertEquals("", connection.getTextBeforeCursor(20, 0).toString())
    assertEquals("", connection.getTextAfterCursor(20, 0).toString())
  }

  @Test
  fun finishComposingCommitsOnceButClosingDoesNot() {
    val connection = openConnection()
    connection.setComposingText("かな", 1)
    assertTrue(connection.finishComposingText())
    assertTrue(connection.finishComposingText())
    connection.setComposingText("unfinished", 1)
    connection.closeConnection()
    assertFalse(connection.commitText("late", 1))
    assertEquals(listOf("text" to "かな"), input)
  }

  @Test
  fun backspaceWithEmptyEditorAndDeletionWithinComposition() {
    val connection = openConnection()
    assertTrue(connection.deleteSurroundingText(1, 0))
    assertTrue(connection.deleteSurroundingTextInCodePoints(1, 0))
    connection.setComposingText("a🙂", 1)
    assertTrue(connection.deleteSurroundingTextInCodePoints(1, 0))
    connection.finishComposingText()
    assertEquals(listOf("backspace" to null, "backspace" to null, "text" to "a"), input)
  }

  @Test
  fun imeClipboardCommitsPreserveStandaloneWhitespaceBeforeExplicitKeys() {
    val info = EditorInfo()
    val connection = openConnection(info)
    assertEquals(EditorInfo.IME_ACTION_SEND, info.imeOptions and EditorInfo.IME_MASK_ACTION)
    val whitespace = listOf("\n", "\r", "\r\n", "\t")
    for (text in whitespace) assertTrue(connection.commitText(text, 1))
    assertTrue(connection.performEditorAction(EditorInfo.IME_ACTION_SEND))
    pressHardwareKey(KeyEvent.KEYCODE_TAB)
    assertEquals(whitespace.map { "text" to it } + listOf("enter" to null, "tab" to null), input)
  }

  @Test
  fun editorActionCommitsCompositionWithoutEnterThenSendsEnterOnNextAction() {
    val connection = openConnection()
    assertTrue(connection.setComposingText("かな", 1))
    assertTrue(connection.performEditorAction(EditorInfo.IME_ACTION_SEND))
    assertEquals(listOf("text" to "かな"), input)
    assertTrue(connection.finishComposingText())
    assertTrue(connection.performEditorAction(EditorInfo.IME_ACTION_SEND))
    assertEquals(listOf("text" to "かな", "enter" to null), input)
  }

  @Test
  fun hardwareReturnCommitsCompositionWithoutEnterThenSendsEnterOnNextKey() {
    val connection = openConnection()
    assertTrue(connection.setComposingText("かな", 1))
    val down = KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_ENTER)
    assertTrue(sink.dispatchKeyEvent(down))
    assertTrue(sink.dispatchKeyEvent(KeyEvent.changeTimeRepeat(down, down.eventTime + 500, 1)))
    assertTrue(sink.dispatchKeyEvent(KeyEvent.changeAction(down, KeyEvent.ACTION_UP)))
    assertEquals(listOf("text" to "かな"), input)
    pressHardwareKey(KeyEvent.KEYCODE_NUMPAD_ENTER)
    assertEquals(listOf("text" to "かな", "enter" to null), input)
  }

  private fun pressHardwareKey(code: Int) {
    assertTrue(sink.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, code)))
    assertTrue(sink.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_UP, code)))
  }

  @Test
  fun imeAndHardwareKeysDoNotRedispatchOrEmitOnKeyUp() {
    val connection = openConnection()
    val keys = listOf(
      KeyEvent.KEYCODE_DEL to "backspace",
      KeyEvent.KEYCODE_ENTER to "enter",
      KeyEvent.KEYCODE_ESCAPE to "escape",
      KeyEvent.KEYCODE_DPAD_UP to "up",
      KeyEvent.KEYCODE_DPAD_DOWN to "down",
      KeyEvent.KEYCODE_DPAD_LEFT to "left",
      KeyEvent.KEYCODE_DPAD_RIGHT to "right",
      KeyEvent.KEYCODE_TAB to "tab",
    )
    for ((code, _) in keys) {
      assertTrue(connection.sendKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, code)))
      assertTrue(connection.sendKeyEvent(KeyEvent(KeyEvent.ACTION_UP, code)))
      pressHardwareKey(code)
    }
    assertEquals(keys.flatMap { (_, kind) -> listOf(kind to null, kind to null) }, input)
  }

  @Test
  fun pastePathsAreDistinctFromOrdinaryImeCommits() {
    val connection = openConnection()
    val clipboard = checkNotNull(activity.getSystemService(ClipboardManager::class.java))
    val text = "\n"
    clipboard.setPrimaryClip(ClipData.newPlainText("terminal", text))
    assertTrue(connection.commitText(text, 1))
    assertTrue(connection.performContextMenuAction(android.R.id.paste))
    assertTrue(sink.dispatchKeyEvent(KeyEvent(0, 0, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_V, 0, KeyEvent.META_CTRL_ON)))
    assertTrue(sink.dispatchKeyEvent(KeyEvent(0, 0, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_V, 0, KeyEvent.META_CTRL_ON)))
    assertEquals(listOf("text" to text, "paste" to text, "paste" to text), input)
  }

  @Test
  fun generationResetRevokesOldConnectionAndDiscardsCompositionWithoutBlurring() {
    val old = openConnection()
    old.setComposingText("old", 1)
    sink.resetGeneration()
    assertTrue(sink.isFocused)
    assertFalse(old.finishComposingText())
    assertFalse(old.commitText("late", 1))
    val next = checkNotNull(sink.onCreateInputConnection(EditorInfo()))
    assertTrue(next.commitText("new", 1))
    assertEquals(listOf("text" to "new"), input)
    assertEquals(listOf(true, true), focus)
  }

  @Test
  fun inactiveSinkCannotReopenAndRejectsLateImeEvents() {
    val connection = openConnection()
    connection.setComposingText("unfinished", 1)
    sink.setInputActive(false)
    assertFalse(sink.isFocused)
    sink.focusInput()
    assertFalse(sink.isFocused)
    assertNull(sink.onCreateInputConnection(EditorInfo()))
    assertFalse(connection.finishComposingText())
    assertFalse(connection.deleteSurroundingText(1, 0))
    assertTrue(input.isEmpty())
    assertEquals(listOf(true, false), focus)
  }
}

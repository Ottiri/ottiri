package com.ottiri.app.terminalinput

import android.content.ClipboardManager
import android.content.Context
import android.graphics.Rect
import android.os.Build
import android.text.Editable
import android.text.InputType
import android.text.Selection
import android.text.SpannableStringBuilder
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.view.inputmethod.TextAttribute

internal class TerminalKeyboardSink(
  context: Context,
  private val emit: (kind: String, text: String?) -> Unit,
  private val reportFocus: (Boolean) -> Unit,
) : View(context) {
  private val ime = context.getSystemService(InputMethodManager::class.java)
  private var connection: TerminalConnection? = null
  private var deadAccent = 0

  init {
    isEnabled = false
    isSaveEnabled = false
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      importantForAutofill = IMPORTANT_FOR_AUTOFILL_NO
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      importantForContentCapture = IMPORTANT_FOR_CONTENT_CAPTURE_NO
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
      isAutoHandwritingEnabled = false
    }
  }

  fun setInputActive(active: Boolean) {
    isEnabled = active
    if (!active) blurInput()
  }

  fun resetGeneration() {
    invalidateConnection()
    reportFocus(isFocused)
    if (isFocused) ime?.restartInput(this)
  }

  fun focusInput() {
    if (!isEnabled || !isAttachedToWindow || !hasWindowFocus()) return
    isFocusableInTouchMode = true
    if (requestFocus()) ime?.showSoftInput(this, 0)
    else isFocusable = false
  }

  fun blurInput() {
    invalidateConnection()
    if (isFocused) ime?.hideSoftInputFromWindow(windowToken, 0)
    isFocusable = false
    clearFocus()
  }

  override fun onFocusChanged(focused: Boolean, direction: Int, previouslyFocusedRect: Rect?) {
    super.onFocusChanged(focused, direction, previouslyFocusedRect)
    if (!focused) {
      invalidateConnection()
      // Do not let focus traversal reopen an editor with no visible control of its own.
      isFocusable = false
    }
    reportFocus(focused)
  }

  override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
    super.onWindowFocusChanged(hasWindowFocus)
    if (!hasWindowFocus) invalidateConnection()
    else if (isEnabled && isFocused) ime?.restartInput(this)
  }

  override fun onDetachedFromWindow() {
    blurInput()
    super.onDetachedFromWindow()
  }

  private fun acceptsInput() = isEnabled && isFocused && isAttachedToWindow && hasWindowFocus()

  private fun invalidateConnection() {
    connection?.discardComposition()
    connection = null
    deadAccent = 0
  }

  override fun onCheckIsTextEditor() = isEnabled

  override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
    if (!isEnabled || !isFocused) return null
    invalidateConnection()
    outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
    // Ask keyboards for an editor action, not an indistinguishable commitText("\n").
    outAttrs.imeOptions = EditorInfo.IME_ACTION_SEND or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or
      EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN
    outAttrs.initialSelStart = 0
    outAttrs.initialSelEnd = 0
    return TerminalConnection().also { connection = it }
  }

  override fun dispatchKeyEvent(event: KeyEvent): Boolean = handleKey(event) || super.dispatchKeyEvent(event)

  @Suppress("DEPRECATION") // Older IMEs can send ACTION_MULTIPLE with committed characters.
  private fun handleKey(event: KeyEvent): Boolean {
    if (!acceptsInput()) return false
    if (event.action == KeyEvent.ACTION_MULTIPLE) {
      val text = event.characters ?: return false
      emitCommitted(text)
      return true
    }
    val key = when (event.keyCode) {
      KeyEvent.KEYCODE_DEL -> "backspace"
      KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> "enter"
      KeyEvent.KEYCODE_ESCAPE -> "escape"
      KeyEvent.KEYCODE_DPAD_UP -> "up"
      KeyEvent.KEYCODE_DPAD_DOWN -> "down"
      KeyEvent.KEYCODE_DPAD_LEFT -> "left"
      KeyEvent.KEYCODE_DPAD_RIGHT -> "right"
      KeyEvent.KEYCODE_TAB -> "tab"
      else -> null
    }
    val paste = event.keyCode == KeyEvent.KEYCODE_PASTE ||
      (event.keyCode == KeyEvent.KEYCODE_V && event.isCtrlPressed && !event.isAltPressed) ||
      (event.keyCode == KeyEvent.KEYCODE_INSERT && event.isShiftPressed)
    val character = event.unicodeChar
    if (!paste && key == null && (character == 0 || Character.isISOControl(character))) return false
    if (event.action != KeyEvent.ACTION_DOWN) return true
    when {
      paste -> if (event.repeatCount == 0) pasteClipboard()
      key == "backspace" && deadAccent != 0 -> deadAccent = 0
      key == "backspace" && connection?.deleteComposition(1, 0, true) == true -> Unit
      // Holding the key that chose an IME candidate must not submit it.
      key == "enter" -> if (event.repeatCount == 0) handleReturn()
      key != null -> {
        deadAccent = 0
        emit(key, null)
      }
      character and KeyCharacterMap.COMBINING_ACCENT != 0 -> {
        deadAccent = character and KeyCharacterMap.COMBINING_ACCENT_MASK
      }
      else -> {
        val combined = if (deadAccent != 0) KeyCharacterMap.getDeadChar(deadAccent, character) else 0
        val prefix = if (combined == 0 && deadAccent != 0) String(Character.toChars(deadAccent)) else ""
        deadAccent = 0
        emitCommitted(prefix + String(Character.toChars(if (combined != 0) combined else character)))
      }
    }
    return true
  }

  private fun handleReturn() {
    deadAccent = 0
    if (connection?.commitCompositionOnReturn() != true) emit("enter", null)
  }

  private fun emitCommitted(text: String) {
    if (text.isNotEmpty()) emit("text", text)
  }

  // Read only for explicit paste actions: an IME sending commitText does not identify its source.
  private fun pasteClipboard() {
    val clip = context.getSystemService(ClipboardManager::class.java)?.primaryClip ?: return
    if (clip.itemCount == 0) return
    val text = clip.getItemAt(0).text?.toString()?.takeIf(String::isNotEmpty) ?: return
    emit("paste", text)
  }

  // Only provisional composing text is editable. A revoked connection never sends into a new generation.
  private inner class TerminalConnection : BaseInputConnection(this@TerminalKeyboardSink, true) {
    private val composing = SpannableStringBuilder().apply { Selection.setSelection(this, 0) }

    override fun getEditable(): Editable = composing

    private fun isCurrent() = connection === this && acceptsInput()

    fun discardComposition() {
      composing.clear()
      composing.clearSpans()
      Selection.setSelection(composing, 0)
    }

    private fun updateSelection() = ime?.updateSelection(
      this@TerminalKeyboardSink,
      Selection.getSelectionStart(composing), Selection.getSelectionEnd(composing),
      getComposingSpanStart(composing), getComposingSpanEnd(composing),
    )

    override fun setComposingText(text: CharSequence, newCursorPosition: Int): Boolean {
      if (!isCurrent()) return false
      val result = super.setComposingText(text.toString(), newCursorPosition)
      updateSelection()
      return result
    }

    override fun finishComposingText(): Boolean = commitText(composing, 1)

    fun commitCompositionOnReturn(): Boolean = composing.isNotEmpty() && finishComposingText()

    override fun commitText(text: CharSequence, newCursorPosition: Int): Boolean {
      if (!isCurrent()) return false
      val committed = text.toString()
      discardComposition()
      updateSelection()
      emitCommitted(committed)
      return true
    }

    override fun replaceText(
      start: Int,
      end: Int,
      text: CharSequence,
      newCursorPosition: Int,
      textAttribute: TextAttribute?,
    ): Boolean {
      if (!isCurrent() || start !in 0..composing.length || end !in start..composing.length) return false
      return commitText(composing.replaceRange(start, end, text), newCursorPosition)
    }

    override fun closeConnection() {
      if (connection === this) invalidateConnection() else discardComposition()
      super.closeConnection()
    }

    fun deleteComposition(before: Int, after: Int, codePoints: Boolean): Boolean {
      if (!isCurrent() || composing.isEmpty()) return false
      val cursor = Selection.getSelectionEnd(composing).coerceIn(0, composing.length)
      val start: Int
      val end: Int
      if (codePoints) {
        val back = before.coerceIn(0, Character.codePointCount(composing, 0, cursor))
        val forward = after.coerceIn(0, Character.codePointCount(composing, cursor, composing.length))
        start = Character.offsetByCodePoints(composing, cursor, -back)
        end = Character.offsetByCodePoints(composing, cursor, forward)
      } else {
        start = cursor - before.coerceIn(0, cursor)
        end = cursor + after.coerceIn(0, composing.length - cursor)
      }
      composing.delete(start, end)
      updateSelection()
      return true
    }

    private fun delete(before: Int, after: Int, codePoints: Boolean): Boolean {
      if (!isCurrent()) return false
      if (!deleteComposition(before, after, codePoints)) {
        repeat(before.coerceAtLeast(0)) { emit("backspace", null) }
      }
      // No forward-delete event; do not let an IME fall back to another edit path.
      return true
    }

    override fun deleteSurroundingText(beforeLength: Int, afterLength: Int) =
      delete(beforeLength, afterLength, false)

    override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int) =
      delete(beforeLength, afterLength, true)

    override fun performEditorAction(actionCode: Int): Boolean {
      if (!isCurrent()) return false
      if (actionCode != EditorInfo.IME_ACTION_SEND && actionCode != EditorInfo.IME_ACTION_NONE &&
        actionCode != EditorInfo.IME_NULL && actionCode != EditorInfo.IME_ACTION_DONE) return false
      handleReturn()
      return true
    }

    override fun sendKeyEvent(event: KeyEvent): Boolean = isCurrent() && handleKey(event)

    override fun performContextMenuAction(id: Int): Boolean {
      if (!isCurrent() || (id != android.R.id.paste && id != android.R.id.pasteAsPlainText)) return false
      pasteClipboard()
      return true
    }
  }
}

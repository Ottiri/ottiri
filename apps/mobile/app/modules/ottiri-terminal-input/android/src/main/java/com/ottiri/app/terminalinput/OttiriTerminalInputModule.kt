package com.ottiri.app.terminalinput

import android.content.Context
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import expo.modules.kotlin.AppContext
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import expo.modules.kotlin.viewevent.EventDispatcher
import expo.modules.kotlin.views.ExpoView
import kotlin.math.roundToInt

class OttiriTerminalInputModule : Module() {
  override fun definition() = ModuleDefinition {
    Name("OttiriTerminalInput")

    View(OttiriTerminalInputView::class) {
      Events("onTerminalInput", "onTerminalFocus")
      Prop("active") { view, active: Boolean? -> view.setInputActive(active == true) }
      Prop("generation") { view, generation: String? -> view.setInputGeneration(generation.orEmpty()) }
      AsyncFunction("focus") { view: OttiriTerminalInputView -> view.focusInput() }
      AsyncFunction("blur") { view: OttiriTerminalInputView -> view.blurInput() }
      OnViewDestroys { view -> view.setInputActive(false) }
    }
  }
}

class OttiriTerminalInputView(context: Context, appContext: AppContext) : ExpoView(context, appContext) {
  override val shouldUseAndroidLayout = true

  private val onTerminalInput by EventDispatcher()
  private val onTerminalFocus by EventDispatcher()
  private var generation = ""
  private val sink = TerminalKeyboardSink(
    context,
    emit = { kind, text ->
      val event = mutableMapOf<String, Any>("generation" to generation, "kind" to kind)
      if (text != null) event["text"] = text
      onTerminalInput(event)
    },
    reportFocus = { focused -> onTerminalFocus(mapOf("generation" to generation, "focused" to focused)) },
  )

  init {
    // The accessible keyboard button is a sibling. This editor must stay visible to Android's IME.
    importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
    minimumHeight = (44 * resources.displayMetrics.density).roundToInt()
    addView(sink, LayoutParams(MATCH_PARENT, MATCH_PARENT))
  }

  internal fun setInputActive(active: Boolean) {
    sink.setInputActive(active)
  }

  internal fun setInputGeneration(next: String) {
    if (generation == next) return
    generation = next
    sink.resetGeneration()
  }

  internal fun focusInput() = sink.focusInput()

  internal fun blurInput() = sink.blurInput()
}

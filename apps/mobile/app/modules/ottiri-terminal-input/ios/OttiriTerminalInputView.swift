import ExpoModulesCore
import UIKit

final class OttiriTerminalInputView: ExpoView {
  let onTerminalInput = EventDispatcher()
  let onTerminalFocus = EventDispatcher()

  var active = false
  var generation: String?

  private let field = TerminalInputField(frame: .zero)
  private var appliedGeneration: String?

  required init(appContext: AppContext? = nil) {
    super.init(appContext: appContext)
    accessibilityElementsHidden = true
    addSubview(field)

    field.onInput = { [weak self] kind, text in
      guard let self, let generation = self.appliedGeneration else { return }
      var event: [String: Any] = ["generation": generation, "kind": kind.rawValue]
      if let text { event["text"] = text }
      self.onTerminalInput(event)
    }
    field.onFocus = { [weak self] focused in
      guard let self, let generation = self.appliedGeneration else { return }
      self.onTerminalFocus(["generation": generation, "focused": focused])
    }
  }

  override func layoutSubviews() {
    super.layoutSubviews()
    field.frame = bounds
  }

  override func willMove(toWindow newWindow: UIWindow?) {
    if newWindow == nil { blur() }
    super.willMove(toWindow: newWindow)
  }

  func applyProps() {
    let generationChanged = generation != appliedGeneration
    if generationChanged {
      field.discardInput()
      appliedGeneration = generation
    }
    let enabled = active && appliedGeneration != nil
    if !enabled { blur() }
    field.isEnabled = enabled
    if active, generationChanged, let generation = appliedGeneration {
      onTerminalFocus(["generation": generation, "focused": field.isFirstResponder])
    }
  }

  func focus() {
    guard field.isEnabled, field.window != nil else { return }
    field.becomeFirstResponder()
  }

  func blur() {
    field.resignFirstResponder()
  }
}

private enum TerminalInputKind: String {
  case text, backspace, enter, escape, up, down, left, right, tab, paste
}

private final class TerminalInputField: UITextField, UITextFieldDelegate {
  var onInput: ((TerminalInputKind, String?) -> Void)?
  var onFocus: ((Bool) -> Void)?

  private var mutationDepth = 0

  private static let terminalKeys: [String: TerminalInputKind] = [
    UIKeyCommand.inputEscape: .escape,
    UIKeyCommand.inputUpArrow: .up,
    UIKeyCommand.inputDownArrow: .down,
    UIKeyCommand.inputLeftArrow: .left,
    UIKeyCommand.inputRightArrow: .right,
    "\t": .tab
  ]

  private lazy var terminalKeyCommands = TerminalInputField.terminalKeys.keys.sorted().map { input in
    let command = UIKeyCommand(input: input, modifierFlags: [], action: #selector(handleTerminalKey(_:)))
    command.wantsPriorityOverSystemBehavior = true
    return command
  }

  override init(frame: CGRect) {
    super.init(frame: frame)
    delegate = self
    isEnabled = false
    isAccessibilityElement = false
    layer.opacity = 0
    autocapitalizationType = .none
    autocorrectionType = .no
    spellCheckingType = .no
    smartQuotesType = .no
    smartDashesType = .no
    smartInsertDeleteType = .no
    textContentType = nil
    if #available(iOS 17.0, *) { inlinePredictionType = .no }
    enablesReturnKeyAutomatically = false
    addTarget(self, action: #selector(flushCommittedText), for: .editingChanged)
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

  override var undoManager: UndoManager? { nil }

  private var acceptsInput: Bool { isEnabled && isFirstResponder && window != nil }

  // UIKit may send editingChanged inside a text mutation, before it updates the marked range.
  private func mutateText<Result>(flush: Bool = true, _ edit: () -> Result) -> Result {
    mutationDepth += 1
    let result = edit()
    mutationDepth -= 1
    if flush { flushCommittedText() }
    return result
  }

  @objc private func flushCommittedText() {
    guard mutationDepth == 0, acceptsInput, markedTextRange == nil, let text, !text.isEmpty else { return }
    discardInput()
    onInput?(.text, text)
  }

  func discardInput() {
    mutateText(flush: false) {
      if markedTextRange != nil { super.unmarkText() }
      text = nil
    }
  }

  override func setMarkedText(_ markedText: String?, selectedRange: NSRange) {
    mutateText(flush: false) { super.setMarkedText(markedText, selectedRange: selectedRange) }
  }

  override func unmarkText() {
    mutateText { super.unmarkText() }
  }

  override func insertText(_ text: String) {
    mutateText { super.insertText(text) }
  }

  override func deleteBackward() {
    if mutationDepth > 0 || markedTextRange != nil {
      mutateText { super.deleteBackward() }
    } else if acceptsInput {
      onInput?(.backspace, nil)
    }
  }

  func textFieldShouldReturn(_ textField: UITextField) -> Bool {
    if acceptsInput {
      if markedTextRange != nil {
        unmarkText()
      } else {
        onInput?(.enter, nil)
      }
    }
    return false
  }

  override func paste(_ sender: Any?) {
    guard acceptsInput, let text = UIPasteboard.general.string, !text.isEmpty else { return }
    // Never insert paste into UIKit: even a single newline must not become Return.
    let containsControl = text.unicodeScalars.contains { scalar in
      switch scalar.properties.generalCategory {
      case .control, .lineSeparator, .paragraphSeparator: return true
      default: return false
      }
    }
    discardInput()
    // Omit rejected content so the caller can report a blocked paste without receiving it.
    onInput?(.paste, containsControl ? nil : text)
  }

  override var keyCommands: [UIKeyCommand]? {
    guard acceptsInput, markedTextRange == nil else { return super.keyCommands }
    // Return, Backspace and paste already have UIKit entry points; do not register them twice.
    return terminalKeyCommands + (super.keyCommands ?? [])
  }

  override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
    switch action {
    case #selector(handleTerminalKey(_:)): return acceptsInput && markedTextRange == nil
    case #selector(paste(_:)): return acceptsInput && UIPasteboard.general.hasStrings
    case #selector(cut(_:)), #selector(copy(_:)), #selector(select(_:)), #selector(selectAll(_:)): return false
    default: return super.canPerformAction(action, withSender: sender)
    }
  }

  @objc private func handleTerminalKey(_ command: UIKeyCommand) {
    guard acceptsInput, markedTextRange == nil, let input = command.input, let kind = Self.terminalKeys[input] else { return }
    onInput?(kind, nil)
  }

  override func resignFirstResponder() -> Bool {
    mutateText(flush: false) {
      discardInput()
      return super.resignFirstResponder()
    }
  }

  func textFieldDidBeginEditing(_ textField: UITextField) { onFocus?(true) }

  func textFieldShouldEndEditing(_ textField: UITextField) -> Bool {
    discardInput()
    return true
  }

  func textFieldDidEndEditing(_ textField: UITextField) {
    discardInput()
    onFocus?(false)
  }
}

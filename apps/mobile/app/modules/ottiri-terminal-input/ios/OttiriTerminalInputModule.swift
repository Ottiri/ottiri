import ExpoModulesCore

public final class OttiriTerminalInputModule: Module {
  public func definition() -> ModuleDefinition {
    Name("OttiriTerminalInput")

    View(OttiriTerminalInputView.self) {
      ViewName("OttiriTerminalInput")
      Events("onTerminalInput", "onTerminalFocus")

      Prop("active", false) { (view, active: Bool) in view.active = active }
      Prop("generation") { (view, generation: String?) in view.generation = generation }
      OnViewDidUpdateProps { (view: OttiriTerminalInputView) in view.applyProps() }

      AsyncFunction("focus") { (view: OttiriTerminalInputView) in view.focus() }
      AsyncFunction("blur") { (view: OttiriTerminalInputView) in view.blur() }
    }
  }
}

// DevTools owns the frontend document. Bind only to the inspector, leaving
// the inspected page's debugger and preload untouched.
export async function observeInspectorFocus(host: Electron.WebContents, report: (editable: boolean) => void) {
  const bridge = host.debugger;
  bridge.attach("1.3");
  bridge.on("message", (_event, method, params) => {
    if (method === "Runtime.bindingCalled" && params.name === "sunamiEditorFocus") {
      report(params.payload === "true");
    }
  });
  await bridge.sendCommand("Runtime.enable");
  await bridge.sendCommand("Runtime.addBinding", { name: "sunamiEditorFocus" });
  await host.executeJavaScript(`(() => {
    function reportFocus() {
      let element = document.activeElement;
      while (element?.shadowRoot?.activeElement) element = element.shadowRoot.activeElement;
      const editable = element instanceof HTMLElement &&
        (element.isContentEditable || element.matches("input, textarea"));
      window.sunamiEditorFocus(String(editable));
    }
    document.addEventListener("focusin", reportFocus, true);
    document.addEventListener("focusout", () => queueMicrotask(reportFocus), true);
    reportFocus();
  })()`);
}

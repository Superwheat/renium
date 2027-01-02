import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import { test } from "node:test";
import * as vm from "node:vm";
import ts from "typescript";

type Handler = (event: Record<string, unknown>) => void;
class Element {
  listeners = new Map<string, Set<Handler>>();
  children: Element[] = [];
  style: Record<string, string> = {};
  className = "";
  width = 100;
  addEventListener(type: string, handler: Handler): void {
    const handlers = this.listeners.get(type) ?? new Set();
    handlers.add(handler);
    this.listeners.set(type, handlers);
  }
  removeEventListener(type: string, handler: Handler): void { this.listeners.get(type)?.delete(handler); }
  dispatch(type: string, event: Record<string, unknown> = {}): void {
    for (const handler of [...this.listeners.get(type) ?? []]) { handler(event); }
  }
  count(): number { return [...this.listeners.values()].reduce((n, handlers) => n + handlers.size, 0); }
  appendChild(child: Element): void { this.children.push(child); }
  setAttribute(): void {}
  getBoundingClientRect(): { left: number; width: number } { return { left: 0, width: this.width }; }
  find(className: string): Element | undefined {
    return this.className === className ? this : this.children.map(child => child.find(className)).find(Boolean);
  }
}

function webview() {
  const source = fs.readFileSync(path.resolve(__dirname, "../../resources/properties.html"), "utf8").split("<script>")[1].split("</script>")[0];
  const tree = ts.createSourceFile("properties.js", source, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);
  const document = Object.assign(new Element(), { createElement: () => new Element() });
  const window = new Element();
  const timers = new Map<number, () => void>();
  let nextTimer = 0;
  const schedule = (callback: () => void) => { timers.set(++nextTimer, callback); return nextTimer; };
  const seeks: number[] = [];
  const context = vm.createContext({
    document, window, stopAudioScrub: null, stopNumberRepeat: null, audioScrubbing: false, audioPlaying: false,
    activePropertyEdit: null, deferredPropertiesMessage: null, typedInput: null, currentNodeTreeId: "a", currentNodeClassName: null,
    allProperties: [{ name: "TimeLength", value: 60 }], allTags: [], allAttributes: [], container: new Element(),
    captureCurrentEditorFocus: () => null, restoreEditorFocusOnNextRender: false, matchesFilter: () => false,
    keepEditorTextFocus: () => undefined, setSoundTimePosition: (value: number) => seeks.push(value),
    setTimeout: schedule, setInterval: schedule,
    clearTimeout: (id: number) => timers.delete(id), clearInterval: (id: number) => timers.delete(id),
  });
  for (const name of ["createAudioPreviewRow", "render", "createSubRows", "createSubRowsForSubProperty", "updateProperties", "applyDeferredPropertiesIfIdle", "endTyping"]) {
    const fn = tree.statements.find(node => ts.isFunctionDeclaration(node) && node.name?.text === name);
    assert.ok(fn, `Missing production function ${name}`);
    vm.runInContext(fn.getText(tree), context);
  }
  return { context, document, window, timers, seeks, run: (code: string) => vm.runInContext(code, context) };
}

test("A change of the shown instance waits until what is being typed is stored", () => {
  const view = webview();
  const shown = () => view.run("allProperties[0].value");
  const update = (nodeTreeId: string, value: number) =>
    view.run(`updateProperties(${JSON.stringify({ nodeTreeId, properties: [{ name: "Transparency", value }] })})`);
  update("a", 0);
  view.run("typedInput = { isConnected: true }");
  update("a", 1);
  assert.equal(shown(), 0);
  view.run(`endTyping({ type: "keydown", key: "5" })`);
  assert.equal(shown(), 0);
  view.run(`endTyping({ type: "focusout" })`);
  assert.equal(shown(), 1);
  view.run("typedInput = { isConnected: true }");
  update("a", 2);
  update("b", 3);
  view.run(`endTyping({ type: "focusout" })`);
  assert.equal(shown(), 3);
});

test("The filter shows the properties whose name, category or type has the text", () => {
  const view = webview();
  const source = fs.readFileSync(path.resolve(__dirname, "../../resources/properties.html"), "utf8");
  view.run(`let filterText = ""; ${/function matchesFilter\(prop\) \{[^]*?\n {8}\}/.exec(source)![0]}`);
  const shown = (text: string) => view.run(`filterText = ${JSON.stringify(text)}; [
    { name: "Transparency", category: "Appearance", type: "number" }, { name: "Size", type: "Vector3" },
  ].filter(matchesFilter).map((prop) => prop.name).join()`);
  assert.deepEqual(["", "trans", "vector", "other", "zzz"].map(shown), ["Transparency,Size", "Transparency", "Size", "Size", ""]);
  const input = Object.assign(new Element(), { value: "" });
  Object.assign(view.context, { filterInput: input, render: () => view.run("drawn = filterText") });
  for (const listener of source.match(/filterInput\.addEventListener\([^]*?\n {8}\}\);/g)!) { view.run(listener); }
  input.value = " Trans ";
  input.dispatch("input");
  assert.equal(view.run("drawn"), "trans");
  input.dispatch("keydown", { key: "Escape" });
  assert.deepEqual([view.run("drawn"), input.value], ["", ""]);
});

test("Ctrl+Z and Ctrl+Shift+Z take back and repeat the edit of the row, or the last one where no row has the focus", () => {
  const view = webview();
  const source = fs.readFileSync(path.resolve(__dirname, "../../resources/properties.html"), "utf8");
  const sent: { type: string; propertyName?: string }[] = [];
  const body = Object.assign(new Element(), { closest: () => null });
  const field = Object.assign(new Element(), { closest: () => ({ dataset: { propertyKey: "Size" } }) });
  const filter = Object.assign(new Element(), { closest: () => null });
  Object.assign(view.context, { Element, requestEditorFocusRestore: () => undefined, vscode: { postMessage: (message: typeof sent[0]) => { sent.push(message); } } });
  Object.assign(view.document, { body });
  view.run(/function undoOrRedo\([^]*?\n {8}\}/.exec(source)![0]);
  view.run(/window\.addEventListener\("keydown"[^]*?\n {8}\}\);/.exec(source)![0]);
  const press = (activeElement: Element, key: string, held: Record<string, boolean | undefined>) => {
    sent.length = 0;
    Object.assign(view.document, { activeElement });
    view.window.dispatch("keydown", { key, preventDefault: () => undefined, ...held });
    return sent.map(({ type, propertyName }) => [type, propertyName]).flat();
  };
  for (const held of [{ ctrlKey: true }, { metaKey: true }]) {
    assert.deepEqual(press(field, "z", held), ["undo", "Size"]);
    assert.deepEqual(press(field, "Z", { ...held, shiftKey: true }), ["redo", "Size"]);
    assert.deepEqual(press(field, "y", held), ["redo", "Size"]);
    assert.deepEqual(press(body, "z", held), ["undo", undefined], "a checkbox or list was drawn anew after its edit");
    assert.deepEqual(press(filter, "z", held), [], "the filter keeps its own undo");
  }
  assert.deepEqual(press(field, "z", {}), []);
});

test("Sound rows do not retain document listeners; drag handlers end on release, blur and rerender", () => {
  const view = webview();
  for (let i = 0; i < 50; i++) { view.run("createAudioPreviewRow({})"); }
  assert.equal(view.document.count(), 0);
  for (const end of ["release", "blur", "render"]) {
    const row = view.run("createAudioPreviewRow({})") as Element;
    row.find("audio-scrubber-track")!.dispatch("mousedown", { button: 0, clientX: 25 });
    assert.equal(view.document.count(), 2);
    view.document.dispatch("mousemove", { clientX: 50 });
    assert.equal(view.seeks.at(-1), 30);
    if (end === "release") { view.document.dispatch("mouseup"); }
    else if (end === "blur") { view.window.dispatch("blur"); }
    else { view.run("render()"); }
    assert.equal(view.document.count() + view.window.count(), 0);
    assert.equal(view.context.audioScrubbing, false);
    const count = view.seeks.length;
    view.document.dispatch("mousemove", { clientX: 90 });
    assert.equal(view.seeks.length, count);
  }
});

test("CFrame webview orientation edits carry the other axes and position", () => {
  const view = webview();
  view.run(`
    var editors = {};
    createExpandableSubProperty = (parent, sub, name, update) => {
      createSubRowsForSubProperty(parent, sub, name, update);
      return document.createElement("div");
    };
    createSubSubRow = (parent, name, axis, value, update) => {
      editors[name + "." + axis] = update;
      return document.createElement("div");
    };
    createSubRows({ name: "CFrame", type: "CFrame", value: {
      Position: {X:1,Y:2,Z:3}, Rotation: {X:30,Y:45,Z:60}
    }});
  `);
  const result = JSON.parse(view.run('JSON.stringify(editors["Orientation.Y"](90))'));
  assert.deepEqual(result, { Position: { X: 1, Y: 2, Z: 3 }, Rotation: { X: 30, Y: 90, Z: 60 } });
});

test("The curve editor keeps values beyond 0 to 1 and the envelopes, also of a point that is dragged", () => {
  const view = webview();
  const source = fs.readFileSync(path.resolve(__dirname, "../../resources/properties.html"), "utf8");
  const canvas = Object.assign(new Element(), {
    width: 260, height: 160, getContext: () => ({}), getBoundingClientRect: () => ({ left: 0, top: 0, width: 260, height: 160 }),
  });
  const shown: Record<string, Element> = { "curve-canvas": canvas };
  Object.assign(view.document, { getElementById: (id: string) => shown[id] ??= new Element() });
  view.run("var currentCurveProperty, currentCurveNodes, curveRange, curveCanvas, curveCtx, selectedNodeIndex, draggingNodeIndex; let curveCanvasListenersAttached = false; function updateCurveEditor() {}");
  for (const name of ["openCurveEditor", "widenCurveRange", "curveHeight", "curveValue", "applyCurveEditor", "closeCurveEditor", "setupCurveCanvasListeners"]) {
    view.run(new RegExp(`function ${name}\\([^]*?\\n {8}\\}`).exec(source)![0]);
  }
  const keypoints = [{ Time: 0, Value: 5, Envelope: 1 }, { Time: 1, Value: -3, Envelope: 0.5 }];
  const edited = (edit: () => void) => {
    let stored: unknown;
    Object.assign(view.context, { shown: { name: "Size", value: { Keypoints: keypoints }, commit: (value: unknown) => { stored = value; } } });
    view.run("openCurveEditor(shown)");
    edit();
    view.run("applyCurveEditor()");
    return JSON.parse(JSON.stringify(stored)).Keypoints;
  };
  assert.deepEqual(edited(() => undefined), keypoints);
  const dragged = edited(() => {
    canvas.dispatch("mousedown", { clientX: 30, clientY: 30 });
    canvas.dispatch("mousemove", { clientX: 30, clientY: 80 });
  });
  assert.deepEqual(dragged, [{ Time: 0, Value: 1, Envelope: 1 }, keypoints[1]]);
});

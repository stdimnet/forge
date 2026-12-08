import { describe, expect, it } from "vitest";
import { EditorState, Text } from "@codemirror/state";
import type { SourceRootEntry } from "@/ipc/phpMeta";
import { EditorView } from "@codemirror/view";
import { mayComplete, serverItemFits, toDiagnostics, toOptions, typesWord } from "./meta";
import { markChange, upsertRoot } from "./sourceRoots";

const composerRoot = (path: string, prefix: string, kind: "source" | "test" = "source"): SourceRootEntry => ({
  path,
  prefix,
  kind,
  origin: "composer",
  overridden: false,
});

describe("PHP metadata in the editor", () => {
  it("asks the backend only where values can be completed", () => {
    expect(mayComplete("$o->setStatus('")).toBe(true);
    expect(mayComplete("$o->sort('total', ")).toBe(true);
    expect(mayComplete("if ($o->status() === 'pa")).toBe(true);
    expect(mayComplete("$data['")).toBe(true);
    expect(mayComplete("Mailer::HTML | ")).toBe(true);
    expect(mayComplete("$total = 1")).toBe(false);
    expect(mayComplete("echo $name")).toBe(false);
  });

  it("asks for the caret's context while a plain word is typed", () => {
    expect(typesWord("        ret")).toBe(true);
    expect(typesWord("pub")).toBe(true);
    expect(typesWord("    public fu")).toBe(true);
    expect(typesWord("$x = ne")).toBe(true);
    expect(typesWord("        ")).toBe(false);
    expect(typesWord("$tot")).toBe(false);
    expect(typesWord("$order->na")).toBe(false);
    expect(typesWord("Order::PA")).toBe(false);
    expect(typesWord("new \\App\\Mo")).toBe(false);
    expect(typesWord("$x = 12")).toBe(false);
  });

  it("keeps the server's items that fit the context", () => {
    const kinds = (context: Parameters<typeof serverItemFits>[0]) => ["keyword", "function", "class", "interface", "constant"].filter((kind) => serverItemFits(context)({ kind }));
    expect(kinds("statement")).toEqual(["function", "class", "interface", "constant"]);
    expect(kinds("file")).toEqual(["function", "class", "interface", "constant"]);
    expect(kinds("classMember")).toEqual(["class", "interface"]);
    expect(kinds("classBody")).toEqual([]);
  });

  it("inserts keywords and stubs with the caret where typing goes on", () => {
    const view = new EditorView({ state: EditorState.create({ doc: "    i" }) });
    const answer = { from: 4, to: 5, items: [{ label: "if", insert: "if ()", kind: "keyword" as const, caret: 4 }], context: "statement" as const };
    const [option] = toOptions(answer, 5);
    expect(option).toMatchObject({ label: "if", type: "keyword" });
    (option.apply as (view: EditorView, c: typeof option, from: number, to: number) => void)(view, option, 4, 5);
    expect(view.state.doc.toString()).toBe("    if ()");
    expect(view.state.selection.main.head).toBe(8);
    view.destroy();
  });

  it("turns problems into struck-through or greyed diagnostics", () => {
    const doc = Text.of(["<?php", "$o->settle();"]);
    const [d] = toDiagnostics(doc, [{ start: 10, end: 16, severity: "weak", message: "Method 'settle' is deprecated", code: "PhpDeprecation", deprecated: true }]);
    expect(d).toMatchObject({ range: { start: { line: 1, character: 4 }, end: { line: 1, character: 10 } }, deprecated: true, source: "PHP", code: "PhpDeprecation" });
  });
});

describe("source roots", () => {
  it("marks, changes and unmarks folders", () => {
    const roots = [composerRoot("app", "App"), composerRoot("tests", "Tests", "test")];
    expect(markChange([], roots, "modules", "source", "Modules")).toEqual([{ path: "modules", prefix: "Modules", kind: "source" }]);
    // Marking a composer.json root as it is changes nothing; as tests it does.
    expect(markChange([], roots, "app", "source", "App")).toEqual([]);
    expect(markChange([], roots, "app", "test", "App")).toEqual([{ path: "app", prefix: "App", kind: "test" }]);
    // Unmarking: composer.json roots get a `none` entry, the user's own go away.
    expect(markChange([], roots, "tests", null, "")).toEqual([{ path: "tests", prefix: "Tests", kind: "none" }]);
    const user: SourceRootEntry = { path: "modules", prefix: "Modules", kind: "source", origin: "user", overridden: false };
    expect(markChange([{ path: "modules", prefix: "Modules", kind: "source" }], [...roots, user], "modules", null, "")).toEqual([]);
    expect(upsertRoot([{ path: "a/", prefix: "A", kind: "source" }], "./a", null)).toEqual([]);
  });
});

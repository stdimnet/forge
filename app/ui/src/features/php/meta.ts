/**
 * PHPStorm metadata and JetBrains attributes in the PHP editor: Forge's inspections
 * (deprecated symbols struck through, expected values, `#[Immutable]` writes, unused
 * `#[Pure]` results, unreachable code after exit points, the PSR-4 namespace check) and the
 * completion of expected arguments, return values and `#[ArrayShape]` keys, or else of what
 * the caret's context allows (variables and keywords in code, modifiers and methods to
 * override in a class body, declarations at file level). Everything is
 * computed by the PHP index in Rust (`php_inspect`, `php_complete`); quick-fixes ("Replace
 * with …", "Set namespace to …") come through Alt+Enter with the other PHP intentions.
 */
import { createEffect, createRoot, on } from "solid-js";
import { EditorState, type Extension, type Text } from "@codemirror/state";
import { ViewPlugin, type EditorView, type ViewUpdate } from "@codemirror/view";
import type { Completion, CompletionContext, CompletionResult } from "@codemirror/autocomplete";
import { KeyRound } from "lucide-solid";
import { phpMetaApi, type PhpCompletion, type PhpCompletionItem, type PhpContext, type PhpProblem } from "@/ipc/phpMeta";
import type { EditorDiagnostic } from "@/ipc/lsp";
import { PHP_INSPECTIONS_SOURCE, publishDiagnostics } from "@/features/lsp/store";
import { registerCompletionItemFilter, registerCompletionKind } from "@/features/lsp/completion";
import { toLsp } from "@/features/lsp/util";
import { languageIdFor } from "@/editor/languages";
import { getSetting } from "@/state/settings";
import { isPluginActive } from "@/state/project";
import { lastStats } from "./status";

export const INSPECTIONS_KEY = "php.inspections.enabled";
const SOURCE = PHP_INSPECTIONS_SOURCE;

registerCompletionKind("key", KeyRound, "property");

const enabled = () => isPluginActive("forge.php") && getSetting<boolean>(INSPECTIONS_KEY, true) !== false;

/** Problems as editor diagnostics (UTF-16 offsets → LSP positions). */
export function toDiagnostics(doc: EditorState["doc"], problems: PhpProblem[]): EditorDiagnostic[] {
  const len = doc.length;
  return problems
    .filter((p) => p.start <= len)
    .map((p) => ({
      range: { start: toLsp(doc, p.start), end: toLsp(doc, Math.min(Math.max(p.end, p.start), len)) },
      severity: p.severity,
      message: p.message,
      source: "PHP",
      code: p.code,
      deprecated: p.deprecated,
      unnecessary: p.unnecessary,
    }));
}

/** Inspect after edits (debounced) and after the index changed. */
function inspections(path: string): Extension {
  return ViewPlugin.define((view) => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let seq = 0;
    const run = async () => {
      timer = undefined;
      const id = ++seq;
      if (!enabled()) {
        publishDiagnostics(path, [], SOURCE);
        return;
      }
      const text = view.state.doc.toString();
      const problems = await phpMetaApi.inspect(path, text).catch(() => null);
      if (id !== seq || !problems) return;
      // Edited meanwhile: the next run publishes.
      if (view.state.doc.toString() !== text) return;
      publishDiagnostics(path, toDiagnostics(view.state.doc, problems), SOURCE);
    };
    const schedule = (delay: number) => {
      clearTimeout(timer);
      timer = setTimeout(() => void run(), delay);
    };
    schedule(300);
    // Again when the index changed (metadata files, attributes elsewhere) or the setting.
    const dispose = createRoot((d) => {
      createEffect(on([lastStats, enabled], () => schedule(0), { defer: true }));
      return d;
    });
    return {
      update(u: ViewUpdate) {
        if (u.docChanged) schedule(600);
      },
      destroy() {
        clearTimeout(timer);
        dispose();
        seq++;
        publishDiagnostics(path, [], SOURCE);
      },
    };
  });
}

/** Replace the answer's range (grown by what was typed since the request). */
function applyItem(item: PhpCompletionItem, answer: PhpCompletion, requestPos: number) {
  return (view: EditorView, _c: Completion, from: number, to: number) => {
    const start = Math.min(answer.from, from);
    const end = Math.max(to, answer.to + (to - requestPos));
    view.dispatch({
      changes: { from: start, to: Math.min(end, view.state.doc.length), insert: item.insert },
      selection: { anchor: start + (item.caret ?? item.insert.length) },
      userEvent: "input.complete",
    });
  };
}

export function toOptions(answer: PhpCompletion, pos: number): Completion[] {
  return answer.items.map((item, i) => ({
    label: item.label,
    displayLabel: item.kind === "method" ? `${item.label}()` : undefined,
    type: item.kind,
    detail: item.detail,
    // Expected values come first, in their declared order.
    boost: 99 - Math.min(i, 98),
    apply: applyItem(item, answer, pos),
  }));
}

/** Cheap check on the text before the caret: inside a call, a comparison or `[`. */
export function mayComplete(before: string): boolean {
  return /[([,|]\s*['"]?[\w\\:]*$/.test(before) || /[=!]==?\s*['"]?[\w\\:]*$/.test(before);
}

/** A plain word is being typed: not a variable, a member or a qualified name. */
export function typesWord(before: string): boolean {
  return /(?<![\w$\\]|->|::)[A-Za-z_]\w*$/.test(before);
}

let lastRequest: { path: string; doc: Text; pos: number; answer: Promise<PhpCompletion | null> } | null = null;

/**
 * The backend's answer at the caret, or null where there is nothing to ask. The completion
 * source and the filter of the server's items ask for the same position: one request.
 */
function answerAt(path: string, ctx: CompletionContext): Promise<PhpCompletion | null> {
  if (!isPluginActive("forge.php")) return Promise.resolve(null);
  const line = ctx.state.doc.lineAt(ctx.pos);
  const before = line.text.slice(0, ctx.pos - line.from);
  if (!ctx.explicit && !mayComplete(before) && !typesWord(before)) return Promise.resolve(null);
  const { doc } = ctx.state;
  if (lastRequest?.path !== path || lastRequest.doc !== doc || lastRequest.pos !== ctx.pos) {
    const answer = phpMetaApi.complete(path, ctx.pos, doc.toString()).catch(() => null);
    lastRequest = { path, doc, pos: ctx.pos, answer };
  }
  return lastRequest.answer.then((answer) => (answer && usable(answer, ctx) ? answer : null));
}

/** Completion from the context does not pop up by itself before a word is typed (after `(` or `=`). */
function usable(answer: PhpCompletion, ctx: CompletionContext): boolean {
  return answer.items.length > 0 && (!answer.context || ctx.explicit || answer.from < ctx.pos);
}

const TYPE_KINDS = new Set(["class", "interface", "enum", "struct", "module"]);

/**
 * Which of the language server's items fit the context: Forge lists the keywords that are
 * valid there. A member declaration starts with a modifier, after which a type may follow.
 */
export function serverItemFits(context: PhpContext): (item: { kind: string }) => boolean {
  if (context === "classBody") return () => false;
  return context === "classMember" ? (item) => TYPE_KINDS.has(item.kind) : (item) => item.kind !== "keyword";
}

registerCompletionItemFilter(async (path, ctx) => {
  if (languageIdFor(path) !== "php") return null;
  const context = (await answerAt(path, ctx))?.context;
  return context ? serverItemFits(context) : null;
});

function completionSource(path: string) {
  return async (ctx: CompletionContext): Promise<CompletionResult | null> => {
    const answer = await answerAt(path, ctx);
    if (!answer || ctx.aborted) return null;
    return { from: Math.min(answer.from, ctx.pos), options: toOptions(answer, ctx.pos), validFor: /^[\w\\:]*$/ };
  };
}

/** The metadata / attribute support of one PHP editor. */
export function phpMetaEditor(path: string): Extension {
  // CodeMirror tracks sources by identity: create the source once per editor.
  const data = [{ autocomplete: completionSource(path) }];
  return [inspections(path), EditorState.languageData.of(() => data)];
}

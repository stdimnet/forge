/**
 * Fallback completion for every file: words already in the document, offered when completion
 * is invoked explicitly (Ctrl+Space / Shift+Space). Languages with their own sources keep
 * them; this adds to them instead of replacing them, and never pops up while typing.
 */
import { EditorState } from "@codemirror/state";
import { completeAnyWord, type CompletionContext, type CompletionResult } from "@codemirror/autocomplete";

/** Plain words rank below every option of a language's own sources (code completion first). */
const WORD_BOOST = -99;

const ranked = (result: CompletionResult | null): CompletionResult | null =>
  result && { ...result, options: result.options.map((o) => ({ ...o, boost: WORD_BOOST })) };

export const explicitWords = (ctx: CompletionContext): CompletionResult | null | Promise<CompletionResult | null> => {
  if (!ctx.explicit) return null;
  const words = completeAnyWord(ctx);
  return words instanceof Promise ? words.then(ranked) : ranked(words);
};

export const wordCompletion = EditorState.languageData.of(() => [{ autocomplete: explicitWords }]);

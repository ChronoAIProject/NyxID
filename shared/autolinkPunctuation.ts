// Shared bare-URL boundaries; vectors live in autolink-punctuation.json.
const SENTENCE_PUNCTUATION =
  /(?![\p{L}\p{N}])[。，、！？；：…・\uFF01-\uFF0F\uFF1A-\uFF20\uFF3B-\uFF40\uFF5B-\uFF65\u3000-\u303F]/u;
// The marks that end an address inside a run of text. Symbols such as ＋ and 〒 are part of it.
const PROSE_START =
  /[\u2026\u3001\u3002\u3008-\u3011\u3014-\u301B\u301D-\u301F\u30FB\uFF01\uFF02\uFF07-\uFF09\uFF0C\uFF0E\uFF1A\uFF1B\uFF1F\uFF3B\uFF3D\uFF5B\uFF5D\uFF5F-\uFF65]/u;
const PAIRS: Record<string, string> = {
  ")": "(",
  "]": "[",
  "}": "{",
  "）": "（",
  "」": "「",
  "』": "『",
  "】": "【",
  "》": "《",
  "〉": "〈",
  "”": "“",
  "’": "‘",
};

export function isInlineLinkCandidate(value: string): boolean {
  return /^(?:https?:\/\/|\/)(?!\/)[^\s\\\p{Cc}]+$/iu.test(value);
}

function asciiLinkEnd(value: string): number {
  const index = value.search(/[^\p{ASCII}]/u);
  if (index < 0) return value.length;
  const ch = value[index]!;
  if (/[”’]/u.test(ch)) {
    return /^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]/u.test(
      value.slice(index + 1),
    ) ? index : value.length;
  }
  if (!PROSE_START.test(ch)) return value.length;
  if (/\p{Ps}/u.test(ch) && !/[a-z0-9]/i.test(value[index - 1] ?? ""))
    return value.length;
  return index;
}

export function bareAutolinkBoundary(value: string): number {
  // One-time NyxID paths have an ASCII token alphabet, so adjacent prose cannot extend them.
  const connect =
    /^(?:https?:\/\/|www\.)[^\s/]+\/connect\/(?:bot\/)?nyx_(?:bcl|clk)_[A-Za-z0-9_-]+/i.exec(
      value,
    );
  if (connect) return connect[0].length;
  let end = asciiLinkEnd(value);
  while (end > 0) {
    const ch = value[end - 1]!;
    const opener = PAIRS[ch];
    if (opener) {
      const part = value.slice(0, end);
      if (part.split(ch).length > part.split(opener).length) {
        end--;
        continue;
      }
      break;
    }
    if (SENTENCE_PUNCTUATION.test(ch) || /[?!.,:;]/u.test(ch)) {
      end--;
      continue;
    }
    break;
  }
  return end;
}

/** Renderer glue supplies provenance and retains its existing URL safety policy. */
export function splitBareAutolinks(
  value: string,
): { text: string; href?: string }[] {
  const parts: { text: string; href?: string }[] = [];
  const starts = /https?:\/\/|www\.|(?:[a-z0-9-]+\.)+[a-z]{2,}(?=[/:?#]|\b)/gi;
  let cursor = 0;
  let match: RegExpExecArray | null;
  while ((match = starts.exec(value))) {
    const start = match.index;
    if (start > cursor) parts.push({ text: value.slice(cursor, start) });
    const rest = value.slice(start);
    const delimiter = rest.search(/[\s<>]/u);
    let extent = delimiter < 0 ? rest.length : delimiter;
    // A second scheme is a new literal; punctuation before it remains text.
    const next = /https?:\/\//gi;
    next.lastIndex = match[0].length;
    let following: RegExpExecArray | null;
    while ((following = next.exec(rest))) {
      const before = rest[following.index - 1]!;
      if (
        SENTENCE_PUNCTUATION.test(before) ||
        /[,;!?)\]}]/u.test(before) ||
        (before.charCodeAt(0) > 127 &&
          SENTENCE_PUNCTUATION.test(
            rest.slice(match[0].length, following.index),
          ))
      ) {
        extent = Math.min(extent, following.index);
        break;
      }
    }
    const text = rest.slice(0, bareAutolinkBoundary(rest.slice(0, extent)));
    if (!text) {
      starts.lastIndex = start + match[0].length;
      continue;
    }
    parts.push({
      text,
      href: /^https?:\/\//i.test(text) ? text : `http://${text}`,
    });
    cursor = start + text.length;
    starts.lastIndex = start + extent;
  }
  if (cursor < value.length) parts.push({ text: value.slice(cursor) });
  return parts;
}

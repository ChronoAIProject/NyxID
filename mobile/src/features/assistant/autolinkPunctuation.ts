import { LinkifyIt, REBuilder } from "linkify-it";
import { bareAutolinkBoundary } from "../../../../shared/autolinkPunctuation";
export {
  bareAutolinkBoundary,
  isInlineLinkCandidate,
  splitBareAutolinks,
} from "../../../../shared/autolinkPunctuation";

/** Call only with linkify provenance; authored Markdown URLs are left intact. */
export function bareAutolinkTarget(value: string): string {
  return value.slice(0, bareAutolinkBoundary(value));
}

// Let the shared boundary rule see interior Unicode punctuation. Linkify 6
// otherwise ends the path at the first such character, even inside a query.
class AssistantLinkPatterns extends REBuilder {
  override get_path_terminator() {
    return new RegExp(
      `${this.src_ZCc}|${this.get_text_separators().source}|(?=[\\x00-\\x7f])(?:${this.src_P})`,
    );
  }
}

export function assistantLinkifier() {
  return new LinkifyIt({
    fuzzyLink: true,
    // Recognize the whole URL so validateLink can reject credentials as a unit.
    urlAuth: true,
    rebuilder: new AssistantLinkPatterns(),
  });
}

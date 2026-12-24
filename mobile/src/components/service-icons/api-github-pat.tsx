// GitHub by access token uses the plain GitHub mark.
import { GithubGlyph } from "./_shared";

export default function ApiGithubPatIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return <GithubGlyph data-slug="api-github-pat" size={size} color={color} />;
}

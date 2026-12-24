// Google Workspace uses the plain Google mark, as its own brand does.
import { GoogleGlyph } from "./_shared";

export default function ApiGoogleWorkspaceIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <GoogleGlyph
      data-slug="api-google-workspace"
      size={size}
      color={color}
    />
  );
}

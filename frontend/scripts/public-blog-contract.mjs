import assert from "node:assert/strict";

/** Validate fetched image resources while leaving inert API examples readable. */
export function blogImagePaths(document) {
  return [...document.querySelectorAll(".public-blog img")].map((image) => {
    const src = image.getAttribute("src");
    assert.match(src ?? "", /^\/cms-media\/[a-f0-9]{64}\.(png|jpg|gif|webp)$/, "Blog images must use bundled media");
    return src.slice(1);
  });
}

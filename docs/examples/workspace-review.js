function openWorkspaceReview(receipt, kind, origin, onPhone) {
  const target = new URL(receipt.window_url ?? receipt.url);
  if (target.protocol !== "https:" || target.origin !== origin || target.username || target.password) {
    throw new Error("Unexpected review origin");
  }
  if (receipt.window_url === undefined) {
    window.location.assign(target.href);
    return;
  }
  if (!["plans", "requests"].includes(kind) ||
      target.href !== origin + "/assistant/review/" + kind + "/" + receipt.id) {
    throw new Error("Unexpected review address");
  }
  const left = Math.round(window.screenX + (window.outerWidth - 480) / 2);
  const top = Math.round(window.screenY + (window.outerHeight - 640) / 2);
  const features = `popup,width=480,height=640,left=${left},top=${top}`;
  if (onPhone || !window.open(target.href + "?popup=1", "_blank", features)) {
    window.location.assign(target.href);
  }
}

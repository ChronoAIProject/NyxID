// The root API alias serves requests, while production advertises login links
// on the canonical API host. Retain that host without changing API routing.
function loginApiOrigins(appEnv, apiUrls) {
  if (appEnv !== "prod") return [];
  const usesNyxIdApi = apiUrls.some((value) => {
    try {
      const url = new URL(value);
      return url.origin === "https://nyxid.ai" && !url.username && !url.password;
    } catch {
      return false;
    }
  });
  return usesNyxIdApi ? ["https://api.nyxid.ai"] : [];
}

module.exports = { loginApiOrigins };

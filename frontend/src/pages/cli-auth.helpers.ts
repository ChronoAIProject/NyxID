export interface CliAuthSearch {
  readonly port?: string;
  readonly state?: string;
  readonly client_ua?: string;
  readonly code_challenge?: string;
}

export function buildCliAuthReturnPath(search: CliAuthSearch): string {
  const params = new URLSearchParams();

  if (search.port) {
    params.set("port", search.port);
  }
  if (search.state) {
    params.set("state", search.state);
  }
  if (search.client_ua) {
    params.set("client_ua", search.client_ua);
  }
  if (search.code_challenge) {
    params.set("code_challenge", search.code_challenge);
  }

  const query = params.toString();
  return query ? `/cli-auth?${query}` : "/cli-auth";
}

export function validCliAuthDelivery(search: CliAuthSearch): boolean {
  return typeof search.state === "string" && /^[a-zA-Z0-9_-]{1,128}$/.test(search.state)
    && typeof search.code_challenge === "string"
    && /^[a-zA-Z0-9_-]{43}$/.test(search.code_challenge);
}

export function cliCallbackUrl(port: unknown): URL | undefined {
  if (typeof port !== "string" && typeof port !== "number") return;
  const value = String(port);
  if (!value || /[^0-9]/.test(value)) return;
  const number = Number(value);
  if (number < 1 || number > 65535) return;
  const url = new URL("http://127.0.0.1/callback");
  url.port = String(number);
  return url;
}

// Validate the wire spelling before the router coerces search values to JSON.
export function validateCliAuthUrl(url: URL): URL {
  const ports = url.searchParams.getAll("port");
  if (ports.length !== 1 || !cliCallbackUrl(ports[0])) {
    url.searchParams.delete("port");
  }
  for (const name of ["state", "code_challenge"]) {
    if (url.searchParams.getAll(name).length !== 1) url.searchParams.delete(name);
  }
  return url;
}

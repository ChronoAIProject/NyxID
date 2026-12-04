import type { StoredAuthSession } from './sessionCoordinator';

/** Revoke only the captured login. Never persist a rotated pair after local
 * sign-out or consult the credentials of a replacement account. */
export async function revokeCapturedSession(
  session: StoredAuthSession,
  baseUrl: string,
  transport: typeof fetch = fetch,
  timeoutMs = 5000,
): Promise<boolean> {
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const operation = async () => {
    const logout = (token: string) => transport(`${baseUrl}/auth/logout`, {
      method: 'POST', headers: { Authorization: `Bearer ${token}` },
      credentials: 'omit', redirect: 'error', signal: controller.signal,
    });
    const response = await logout(session.accessToken);
    if (response.ok) return true;
    if (response.status !== 401 || !session.refreshToken) return false;
    const refresh = await transport(`${baseUrl}/auth/refresh`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ refresh_token: session.refreshToken }),
      credentials: 'omit', redirect: 'error', signal: controller.signal,
    });
    // The server has already refused this refresh authority. Other errors do
    // not establish revocation and must remain unconfirmed.
    if (refresh.status === 401) return true;
    if (!refresh.ok) return false;
    const body: unknown = await refresh.json();
    if (!body || typeof body !== 'object' || !('access_token' in body)
      || typeof body.access_token !== 'string' || !body.access_token) return false;
    return (await logout(body.access_token)).ok;
  };
  try {
    return await Promise.race([
      operation(),
      new Promise<false>(resolve => {
        timer = setTimeout(() => { controller.abort(); resolve(false); }, timeoutMs);
      }),
    ]);
  } catch {
    return false;
  } finally {
    clearTimeout(timer);
    controller.abort();
  }
}

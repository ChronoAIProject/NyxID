import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api-client";
import { savedLoginMetadataSchema, type SavedLogin, type SavedLoginInput } from "@/schemas/saved-logins";

export function useSavedLogins(owner: string | null = null, enabled = true) {
  return useQuery({
    queryKey: ["saved-logins", owner],
    enabled,
    queryFn: () =>
      api.get<SavedLogin[]>(
        `/saved-logins${owner === "all" ? "?available=true" : owner ? `?owner_id=${encodeURIComponent(owner)}` : ""}`,
      ),
  });
}
// Secrets are sent directly and never become cached mutation variables.
function writeBody(input: SavedLoginInput) {
  return {
    ...input,
    password: input.password || null,
    totp_secret: input.totp_secret || null,
  };
}

function clearBody(body: ReturnType<typeof writeBody>) {
  body.username = "";
  body.password = null;
  body.totp_secret = null;
}

export async function createSavedLogin(
  input: SavedLoginInput,
  owner: string | null,
  requestId: string,
  authorityGuard: () => void,
) {
  const body = { request_id: requestId, login: writeBody(input) };
  try {
    const response = await api.post<unknown>(
      `/saved-logins/creations${owner ? `?owner_id=${encodeURIComponent(owner)}` : ""}`,
      body,
      { authorityGuard },
    );
    const metadata = savedLoginMetadataSchema.safeParse(response);
    if (!metadata.success) throw new Error("Invalid saved login metadata");
    return metadata.data;
  } finally {
    clearBody(body.login);
  }
}

export async function replaceSavedLogin(
  input: SavedLoginInput,
  id: string,
  authorityGuard: () => void,
) {
  const body = writeBody(input);
  try {
    return await api.put<SavedLogin>(`/saved-logins/${id}`, body, { authorityGuard });
  } finally {
    clearBody(body);
  }
}

export function useDeleteSavedLogin() {
  const query = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => api.delete(`/saved-logins/${id}`),
    onSuccess: () => query.invalidateQueries({ queryKey: ["saved-logins"] }),
  });
}

import { useConsentStore } from "@/stores/consent-store";
import { useServiceCardView } from "@/stores/service-card-view-store";
import { create } from "zustand";
import type { User, LoginResponse } from "@/types/api";
import { api, apiClient, ApiError } from "@/lib/api-client";
import {
  identify as telemetryIdentify,
  reset as telemetryReset,
} from "@/lib/telemetry";
import { useAssistantContextStore } from "@/stores/assistant-context-store";
import { useAssistantDraftStore } from "@/stores/assistant-draft-store";
import { useAssistantPinsStore } from "@/stores/assistant-pins-store";
import { transitionAssistantIdentity } from "@/lib/assistant/identity";
import { forgetAppEntry, rememberAppEntry } from "@/lib/app-entry-hint";
import { advanceAuthRevision, getAuthRevision } from "@/lib/auth-revision";

const MFA_REQUIRED_ERROR_CODE = 2002;
let authCheckSequence = 0;

function clearAccountLocalState(): void {
  try {
    localStorage.removeItem("nyxid.assistant.wirelog.v1");
  } catch {
    // Storage may be unavailable. Always finish clearing the account.
  }
  useServiceCardView.setState({
    accountId: undefined,
    filters: undefined,
    expanded: [],
    savedViewId: undefined,
  });
  useAssistantContextStore.getState().clear();
  useAssistantDraftStore.getState().clear();
}

function clearAccountIdentity(): void {
  forgetAppEntry();
  // Reset attribution before publishing the cleared account state.
  telemetryReset();
  useConsentStore.getState().bindAccount(null);
  useAssistantPinsStore.getState().bindAccount(null);
  clearAccountLocalState();
  transitionAssistantIdentity(null);
}

function applyIdentityTransition(
  previousUser: User | null,
  nextUser: User | null,
): void {
  useConsentStore.getState().bindAccount(nextUser?.id ?? null);
  useAssistantPinsStore.getState().bindAccount(nextUser?.id ?? null);
  if (previousUser?.id === nextUser?.id) return;
  telemetryReset();
  useServiceCardView.setState({
    accountId: nextUser?.id,
    filters: undefined,
    expanded: [],
    savedViewId: undefined,
  });
  if (previousUser !== null) clearAccountLocalState();
  transitionAssistantIdentity(nextUser?.id ?? null);
}

interface LoginResult {
  readonly mfaRequired: boolean;
  readonly response?: LoginResponse;
}

interface AuthState {
  readonly user: User | null;
  readonly isAuthenticated: boolean;
  readonly isLoading: boolean;
  readonly sessionVerificationUnavailable: boolean;
  readonly mfaRequired: boolean;
  readonly mfaToken: string | null;
}

interface AuthActions {
  readonly login: (email: string, password: string) => Promise<LoginResult>;
  readonly logout: () => Promise<void>;
  readonly checkAuth: (options?: {
    ephemeral?: boolean;
    requireSession?: boolean;
    /** QR session handoff: clear the unconfirmed identity and fence restoration. */
    isCurrent?: () => boolean;
  }) => Promise<boolean>;
  readonly setUser: (user: User | null) => void;
  readonly setMfaRequired: (required: boolean, token: string | null) => void;
  readonly clearMfaState: () => void;
}

type AuthStore = AuthState & AuthActions;

export const useAuthStore = create<AuthStore>((set, get) => ({
  user: null,
  isAuthenticated: false,
  isLoading: true,
  sessionVerificationUnavailable: false,
  mfaRequired: false,
  mfaToken: null,

  login: async (email: string, password: string): Promise<LoginResult> => {
    try {
      const response = await api.post<LoginResponse>("/auth/login", {
        email,
        password,
        client: "web",
      });

      // Standalone pages need the confirmed profile and feature flags before
      // navigation; they may never mount a user query to populate the store.
      await get().checkAuth({ requireSession: true });

      return { mfaRequired: false, response };
    } catch (error) {
      if (
        error instanceof ApiError &&
        error.errorCode === MFA_REQUIRED_ERROR_CODE
      ) {
        const sessionToken =
          (error.errorResponse as { session_token?: string }).session_token ??
          null;
        set({
          mfaRequired: true,
          mfaToken: sessionToken,
        });
        return { mfaRequired: true };
      }
      throw error;
    }
  },

  logout: async (): Promise<void> => {
    // Publish the local sign-out before waiting for the network. Older profile
    // reads cannot restore identity or the presentation hint after this point.
    advanceAuthRevision();
    clearAccountIdentity();
    set({ user: null, isAuthenticated: false, isLoading: false,
      sessionVerificationUnavailable: false, mfaRequired: false, mfaToken: null });
    await api.post<void>("/auth/logout");
  },

  checkAuth: async ({
    ephemeral = false,
    requireSession = false,
    isCurrent,
  } = {}): Promise<boolean> => {
    if (isCurrent && !isCurrent()) return false;
    // Scoped QR restoration owns its loading UI and may be cancelled on unmount.
    if (isCurrent) {
      // The delivered cookie may belong to a different account. No old identity
      // is authoritative while its replacement profile is still unconfirmed.
      advanceAuthRevision();
      clearAccountIdentity();
      set({ user: null, isAuthenticated: false });
    } else {
      set({ isLoading: ephemeral || !get().isAuthenticated });
    }
    const sequence = ++authCheckSequence;
    const revision = getAuthRevision();
    const current = () => sequence === authCheckSequence && revision === getAuthRevision()
      && (!isCurrent || isCurrent());
    const authorityGuard = () => {
      if (!current()) throw new Error("Profile restoration cancelled");
    };
    try {
      const user =
        ephemeral || isCurrent
          ? await apiClient<User>("/users/me", {
              preserveSessionOn401: true,
              authorityGuard,
            })
          : await api.get<User>("/users/me", { preserveSessionOn401: true, authorityGuard });
      authorityGuard();
      applyIdentityTransition(get().user, user);
      advanceAuthRevision();
      rememberAppEntry();
      set({
        user,
        isAuthenticated: true,
        sessionVerificationUnavailable: false,
        ...(!isCurrent && { isLoading: false }),
        mfaRequired: false,
        mfaToken: null,
      });
      // Bind explicit events to the freshly restored account.
      if (!ephemeral) telemetryIdentify(user.id);
      return true;
    } catch (error) {
      if (!current()) {
        if (requireSession) throw error;
        return false;
      }
      // Scoped failures retain pending MFA and leave global loading untouched.
      if (isCurrent) {
        if (requireSession) throw error;
        return false;
      }
      if (error instanceof ApiError && error.status === 401) {
        advanceAuthRevision();
        // Session expired / server rejected — this is a sign-out path
        // and must reset the telemetry identity before we wipe state
        // so no later event retains the former account.
        if (!ephemeral) {
          clearAccountIdentity();
        } else {
          useAssistantPinsStore.getState().bindAccount(null);
          transitionAssistantIdentity(null);
        }
        set({ user: null, isAuthenticated: false, isLoading: false, sessionVerificationUnavailable: false });
      } else {
        set({
          isLoading: false,
          sessionVerificationUnavailable: error instanceof ApiError
            && error.status === 503 && error.errorResponse.error === "oauth_authority_unavailable",
        });
      }
      if (requireSession) throw error;
      return false;
    }
  },

  setUser: (user: User | null): void => {
    advanceAuthRevision();
    const previousUser = get().user;
    if (user === null) {
      clearAccountIdentity();
    } else {
      applyIdentityTransition(previousUser, user);
      rememberAppEntry();
    }
    set({ user, isAuthenticated: user !== null });
    if (user !== null) {
      telemetryIdentify(user.id);
    }
  },

  setMfaRequired: (required: boolean, token: string | null): void => {
    set({ mfaRequired: required, mfaToken: token });
  },

  clearMfaState: (): void => {
    set({ mfaRequired: false, mfaToken: null });
  },
}));

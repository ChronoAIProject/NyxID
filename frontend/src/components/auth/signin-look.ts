import { createContext, useContext } from "react";

export type LoginAppearance = "default" | "signin";

/**
 * The sign-in pages' look (DESIGN.md "Sign-in pages") reaches every sign-in part through this context:
 * AuthLayout provides "signin", so /login and /register restyle while the same parts elsewhere (approval
 * pages, NyxBot onboarding) keep the default. A part's own `appearance` prop wins when given.
 */
export const LoginAppearanceContext = createContext<LoginAppearance>("default");

export function useLoginAppearance(own?: LoginAppearance): LoginAppearance {
  const inherited = useContext(LoginAppearanceContext);
  return own ?? inherited;
}

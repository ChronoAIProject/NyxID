import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useLayoutEffect, useRef } from "react";
import { Link, Outlet, useLocation } from "@tanstack/react-router";
import { Moon, Sun } from "lucide-react";
import { GitHubButton } from "@/components/shared/github-button";
import { NyxidIcon } from "@/components/brand/nyxid-icon";
import { SigninArt } from "@/components/auth/signin-art";
import { LoginAppearanceContext } from "@/components/auth/signin-look";
import { useLogoHref } from "@/hooks/use-logo-href";
import { useApplyTheme } from "@/hooks/use-theme";
import { usePublicTheme, usePublicThemeElement } from "@/features/public-site/public-theme";
import "@/components/auth/signin.css";
import { skillSetupReturn } from "@/lib/assistant/skill-template-handoff";
import { SkillTemplateAuthLayout } from "@/components/assistant/skill-template-preview";
import "@/features/website-a/public-reading.css";

/**
 * Sign-in and sign-up (DESIGN.md "Sign-in pages"): one screen holding a split card. The whole frame is the
 * dithered NyxID mark; the form sits in its own card on the left. Colours are the assistant's, following the
 * public day/night choice, which never changes the app's own theme preference.
 */
export function AuthLayout() {
  const search = useLocation({ select: (location) => location.searchStr });
  const setup = skillSetupReturn(new URLSearchParams(search).get("return_to") ?? undefined);
  return setup
    ? <SkillTemplateAuthLayout slug={setup.skill}><Outlet /></SkillTemplateAuthLayout>
    : <StandardAuthLayout />;
}

function StandardAuthLayout() {
  const { i18n } = useUiTranslation();
  useApplyTheme("assistant");
  const scope = useRef<HTMLDivElement>(null);
  const theme = usePublicThemeElement(scope);
  const logoHref = useLogoHref();
  const language = i18n.resolvedLanguage?.startsWith("zh") ? "zh" : "en";
  const open = useRef<HTMLDivElement>(null);
  const { card, column, middle, form } = useFitColumn();

  return (
    <div ref={scope} className="signin bg-background text-foreground">
      <div className="signin-frame">
        <div className="signin-split">
          <SigninArt openRef={open} theme={theme === "dark" ? "dark" : "light"} />
          <section ref={card} className="signin-card">
            <div ref={column} className="signin-column">
              <div className="mx-auto w-full max-w-[460px] pt-1">
                <Link
                  to={logoHref}
                  className="inline-flex min-h-11 items-center gap-1.5 rounded-lg type-assistant-logo text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep"
                >
                  <NyxidIcon className="h-[22px] w-[22px]" alt="" />
                  <span>NyxID</span>
                </Link>
              </div>
              <SigninThemeToggle language={language} />
              <div ref={middle} className="signin-mid">
                <div ref={form} className="signin-form">
                  <LoginAppearanceContext.Provider value="signin">
                    <Outlet />
                  </LoginAppearanceContext.Provider>
                </div>
              </div>
              <footer className="flex flex-col items-center gap-1.5 pt-2.5 text-center">
                <GitHubButton
                  label={translateUi("View source on GitHub")}
                  size={16}
                  className="type-secondary-emphasis text-muted-foreground hover:text-foreground"
                />
                <p className="type-secondary text-faint">{translateUi("By continuing, you agree to NyxID's")}{" "}
                  <a href="/terms" className="underline underline-offset-2 hover:text-foreground">{translateUi("Terms of Service")}</a>{" "}{translateUi("and")}{" "}
                  <a href="/privacy" className="underline underline-offset-2 hover:text-foreground">{translateUi("Privacy Policy")}</a>{translateUi(".")}</p>
              </footer>
            </div>
          </section>
          <div ref={open} className="signin-open" />
        </div>
      </div>
    </div>
  );
}

/** The public day/night switch: changes the sign-in pages' colours, never the app's own theme. */
function SigninThemeToggle({ language }: { readonly language: "en" | "zh" }) {
  const { theme, toggleTheme } = usePublicTheme();
  const label = language === "zh"
    ? (theme === "dark" ? "切换日间模式" : "切换夜间模式")
    : (theme === "dark" ? "Switch to day mode" : "Switch to night mode");
  return (
    <button
      type="button"
      onClick={toggleTheme}
      aria-label={label}
      className="assistant-ui absolute top-4 right-4 z-[1] grid size-8 place-items-center rounded-lg text-muted-foreground transition-colors duration-150 hover:bg-overlay hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep"
    >
      {theme === "dark" ? <Sun className="size-4" aria-hidden="true" /> : <Moon className="size-4" aria-hidden="true" />}
    </button>
  );
}

/**
 * Keep the card's column inside the card: when the logo, form and footer need more height than the card has,
 * scale the column down as one unit (so nothing overlaps and nothing scrolls). Phones stack instead.
 */
function useFitColumn() {
  const card = useRef<HTMLElement>(null);
  const column = useRef<HTMLDivElement>(null);
  const middle = useRef<HTMLDivElement>(null);
  const form = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const cardEl = card.current;
    const columnEl = column.current;
    const middleEl = middle.current;
    const formEl = form.current;
    if (!cardEl || !columnEl || !middleEl || !formEl) return;
    let frame = 0;
    const fit = () => {
      columnEl.style.transform = "";
      columnEl.style.width = "";
      columnEl.style.height = "";
      if (typeof window.matchMedia === "function" && window.matchMedia("(max-width: 899px)").matches) return;
      const padding = getComputedStyle(middleEl);
      const others = columnEl.clientHeight - middleEl.offsetHeight;
      const need = others + formEl.offsetHeight + parseFloat(padding.paddingTop) + parseFloat(padding.paddingBottom);
      const available = cardEl.clientHeight;
      if (available > 0 && need > available + 1) {
        const scale = Math.max(0.5, available / need);
        columnEl.style.width = `${cardEl.clientWidth / scale}px`;
        columnEl.style.height = `${available / scale}px`;
        columnEl.style.transform = `scale(${scale})`;
      }
    };
    const soon = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(fit);
    };
    fit();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(soon);
    observer?.observe(cardEl);
    observer?.observe(formEl);
    window.addEventListener("resize", soon);
    void document.fonts?.ready.then(soon);
    return () => {
      cancelAnimationFrame(frame);
      observer?.disconnect();
      window.removeEventListener("resize", soon);
    };
  }, []);
  return { card, column, middle, form };
}

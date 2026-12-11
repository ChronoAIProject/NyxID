import { Component, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { NotFoundPage } from "@/components/shared/not-found-page";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { describeRootError, reloadPage, rootErrorMessage } from "@/lib/root-error";

type Failure = ReturnType<typeof describeRootError>;

function RootErrorPage({ failure }: { failure: Failure }) {
  const { t } = useUiTranslation();
  return (
    <main role="alert" className="grid min-h-dvh place-items-center bg-background text-foreground">
      <NotFoundPage
        code={failure.errorClass}
        title={t(rootErrorMessage(failure.asset))}
        description={null}
        action={<Button variant="primary" onClick={() => reloadPage(failure.asset)}>{t("Reload")}</Button>}
      />
    </main>
  );
}

export class AppErrorBoundary extends Component<{ children: ReactNode }, { failure: Failure | null }> {
  state: { failure: Failure | null } = { failure: null };

  static getDerivedStateFromError(error: unknown) {
    return { failure: describeRootError(error) };
  }

  render() {
    return this.state.failure ? <RootErrorPage failure={this.state.failure} /> : this.props.children;
  }
}

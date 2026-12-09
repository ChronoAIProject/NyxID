import { useEffect, useRef, useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { api, ApiError } from "@/lib/api-client";
import { resendVerificationSchema } from "@/schemas/auth";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";

type ResendVerificationProps = {
  email?: string;
  fromMobile?: boolean;
};

export function ResendVerification(props: ResendVerificationProps) {
  return <ResendVerificationForm key={props.email ?? null} {...props} />;
}

function ResendVerificationForm({
  email,
  fromMobile = false,
}: ResendVerificationProps) {
  useUiTranslation();
  const form = useAppForm({
    resolver: zodResolver(resendVerificationSchema),
    defaultValues: { email: email ?? "" },
  });
  const recipient = form.watch("email").trim().toLowerCase();
  const busy = useRef(false);
  const mounted = useRef(true);
  const [feedback, setFeedback] = useState<{
    recipient: string;
    error: boolean;
    message: string;
  }>();
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  async function resend(values: { email: string }) {
    if (busy.current) return;
    busy.current = true;
    setFeedback(undefined);
    try {
      await api.post("/auth/resend-verification", {
        email: values.email,
        from_mobile: fromMobile,
      });
      if (mounted.current)
        setFeedback({
          recipient: values.email.trim().toLowerCase(),
          error: false,
          message:
            "If this account needs verification, a new link will be sent. Check your inbox.",
        });
    } catch (error) {
      if (mounted.current)
        setFeedback({
          recipient: values.email.trim().toLowerCase(),
          error: true,
          message:
            error instanceof ApiError && error.status === 429
              ? "Please wait before requesting another verification email."
              : "Could not request a verification email. Please try again.",
        });
    } finally {
      busy.current = false;
    }
  }

  const controls = (
    <>
      {email === undefined && (
        <FormField
          control={form.control}
          name="email"
          render={({ field }) => (
            <FormItem>
              <FormLabel>{translateUi("Email")}</FormLabel>
              <FormControl>
                <Input {...field} type="email" autoComplete="email" />
              </FormControl>
              <FormMessage />
            </FormItem>
          )}
        />
      )}
      <Button
        type={email === undefined ? "submit" : "button"}
        variant="outline"
        disabled={form.formState.isSubmitting}
        onClick={
          email === undefined
            ? undefined
            : () => void form.handleSubmit(resend)()
        }
      >
        {translateUi("Resend verification email")}
      </Button>
      {feedback?.recipient === recipient && (
        <p
          role={feedback.error ? "alert" : "status"}
          className="type-body text-muted-foreground"
        >
          {translateUi(feedback.message)}
        </p>
      )}
    </>
  );

  return (
    <Form {...form}>
      {email === undefined ? (
        <form
          noValidate
          aria-label={translateUi("Resend verification email")}
          className="space-y-3"
          onSubmit={form.handleSubmit(resend)}
        >
          {controls}
        </form>
      ) : (
        <div className="space-y-3">{controls}</div>
      )}
    </Form>
  );
}

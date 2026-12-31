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
  offerId?: string;
};

export function ResendVerification(props: ResendVerificationProps) {
  // Recipient changes reset presentation, but must retain in-flight identities.
  const inFlight = useRef(new Set<string>());
  const [pendingRecipients, setPendingRecipients] = useState<string[]>([]);

  async function request(email: string): Promise<boolean> {
    const recipient = email.trim().toLowerCase();
    if (inFlight.current.has(recipient)) return false;
    inFlight.current.add(recipient);
    setPendingRecipients([...inFlight.current]);
    try {
      await api.post("/auth/resend-verification", {
        email,
        from_mobile: props.fromMobile ?? false,
        ...(props.offerId && { offer_id: props.offerId }),
      });
      return true;
    } finally {
      inFlight.current.delete(recipient);
      setPendingRecipients([...inFlight.current]);
    }
  }

  return (
    <ResendVerificationForm
      key={props.email ?? null}
      email={props.email}
      request={request}
      pendingRecipients={pendingRecipients}
    />
  );
}

function ResendVerificationForm({
  email,
  request,
  pendingRecipients,
}: {
  email?: string;
  request: (email: string) => Promise<boolean>;
  pendingRecipients: string[];
}) {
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
      const sent = await request(values.email);
      if (sent && mounted.current)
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
        disabled={
          form.formState.isSubmitting || pendingRecipients.includes(recipient)
        }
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

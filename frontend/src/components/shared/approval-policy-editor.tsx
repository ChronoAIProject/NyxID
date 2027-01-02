import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Label } from "@/components/ui/label";
import { useId, useState } from "react";
import { Plus, Trash2 } from "lucide-react";
import { Button, ButtonIcon } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { approvalVerbLabels, approvalVerbs, canAddApprovalKey } from "@/lib/approval-policies";
import type {
  ApprovalEffect,
  ApprovalMode,
  ApprovalRule,
  ApprovalVerb,
} from "@/types/approvals";

const approvalMethods = [
  "GET",
  "POST",
  "PUT",
  "PATCH",
  "DELETE",
  "HEAD",
  "OPTIONS",
  "EXEC",
  "TUNNEL",
] as const;

const effectLabels: Record<ApprovalEffect, string> = {
  require_approval: "Require approval",
  auto_allow: "Auto allow",
  deny: "Deny",
};

interface ApprovalPolicyEditorProps {
  readonly exact?: boolean;
  readonly apiKeys?: readonly Pick<import("@/types/api").ApiKey, "id" | "name" | "created_by_app">[];
  readonly keysEditable?: boolean;
  readonly onSaveExact?: (
    rules: readonly ApprovalRule[],
    defaultEffect: ApprovalEffect | null,
  ) => void;
  readonly approvalMode: ApprovalMode;
  readonly defaultEffect: ApprovalEffect | null;
  readonly disabled?: boolean;
  readonly rules: readonly ApprovalRule[];
  readonly onSave: (
    rules: readonly ApprovalRule[],
    defaultEffect: ApprovalEffect,
  ) => void;
}

export function ApprovalPolicyEditor({
  exact = false,
  apiKeys = [],
  keysEditable = true,
  onSaveExact,
  approvalMode,
  defaultEffect,
  disabled = false,
  rules,
  onSave,
}: ApprovalPolicyEditorProps) {
  useUiTranslation();
  const defaultId = useId();
  const [draftRules, setDraftRules] = useState<readonly ApprovalRule[]>(rules);
  const [draftDefaultEffect, setDraftDefaultEffect] =
    useState<ApprovalEffect | null>(
      exact ? defaultEffect : (defaultEffect ?? "auto_allow"),
    );
  const canSave =
    !disabled &&
    (keysEditable ||
      !draftRules.some((rule) => (rule.api_key_ids?.length ?? 0) > 0));

  function updateRule(index: number, update: Partial<ApprovalRule>) {
    setDraftRules((current) =>
      current.map((rule, idx) => {
        if (idx !== index) return rule;
        const next = { ...rule, ...update };
        return (next.api_key_ids?.length ?? 0) > 0
          ? { ...next, mode: "per_request" }
          : next;
      }),
    );
  }

  function removeKey(index: number, key: string) {
    const remaining = (draftRules[index]?.api_key_ids ?? []).filter(
      (id) => id !== key,
    );
    if (remaining.length === 0) removeRule(index);
    else updateRule(index, { api_key_ids: remaining });
  }
  function toggleMethod(index: number, method: string, checked: boolean) {
    const current = draftRules[index];
    if (!current) return;
    const next = new Set(current.methods);
    if (checked) {
      next.add(method);
    } else {
      next.delete(method);
    }
    updateRule(index, { methods: Array.from(next) });
  }

  function toggleVerb(index: number, verb: ApprovalVerb, checked: boolean) {
    const current = draftRules[index];
    if (!current) return;
    const next = new Set(current.verbs);
    if (checked) {
      next.add(verb);
    } else {
      next.delete(verb);
    }
    updateRule(index, { verbs: approvalVerbs.filter((v) => next.has(v)) });
  }

  function addRule() {
    setDraftRules((current) => [
      ...current,
      {
        methods: [],
        resource_pattern: "*",
        verbs: [],
        effect: "require_approval",
        mode: approvalMode,
      },
    ]);
  }

  function moveRule(index: number, direction: number) {
    setDraftRules((current) => {
      const next = [...current];
      const target = index + direction;
      if (target < 0 || target >= next.length) return current;
      [next[index], next[target]] = [next[target]!, next[index]!];
      return next;
    });
  }
  function removeRule(index: number) {
    setDraftRules((current) => current.filter((_, idx) => idx !== index));
  }

  return (
    <div className="space-y-3">
      <div className="grid grid-cols-[auto_minmax(0,190px)] items-center justify-start gap-2">
        <Label htmlFor={defaultId}>{translateUi("Default")}</Label>
        <Select
          value={draftDefaultEffect ?? "legacy"}
          disabled={exact && disabled}
          onValueChange={(value) =>
            setDraftDefaultEffect(
              value === "legacy" ? null : (value as ApprovalEffect),
            )
          }
        >
          <SelectTrigger id={defaultId} className="mt-0!">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {exact && (
              <SelectItem value="legacy">
                {translateUi("Keep legacy fallback")}
              </SelectItem>
            )}
            <SelectItem value="auto_allow">
              {translateUi("Auto allow unmatched")}
            </SelectItem>
            <SelectItem value="require_approval">
              {translateUi("Require approval unmatched")}
            </SelectItem>
            <SelectItem value="deny">
              {translateUi("Deny unmatched")}
            </SelectItem>
          </SelectContent>
        </Select>
      </div>

      {draftRules.length === 0 ? (
        <div className="rounded-lg bg-overlay px-3 py-2 text-13 text-muted-foreground">
          {translateUi("No advanced rules configured.")}
        </div>
      ) : (
        <div className="space-y-3">
          {draftRules.map((rule, index) => (
            <div
              key={index}
              className="space-y-3 rounded-lg border border-border p-3"
            >
              <div className="flex items-center justify-between gap-3">
                <span className="type-row-title">
                  {translateUi("Rule ")}
                  {index + 1}
                </span>
                <Button
                  variant="ghost"
                  size="icon"
                  onClick={() => removeRule(index)}
                  disabled={disabled}
                  title={translateUi("Remove rule")}
                >
                  <Trash2 className="h-4 w-4 text-muted-foreground" />
                </Button>
              </div>

              {exact && (
                <div className="space-y-2">
                  <div className="flex gap-2">
                    <Button
                      variant="outline"
                      disabled={disabled || index === 0}
                      onClick={() => moveRule(index, -1)}
                    >
                      {translateUi("Move rule up")}
                    </Button>
                    <Button
                      variant="outline"
                      disabled={disabled || index === draftRules.length - 1}
                      onClick={() => moveRule(index, 1)}
                    >
                      {translateUi("Move rule down")}
                    </Button>
                  </div>
                  <p className="type-secondary text-text-tertiary">
                    {translateUi("Applies to")}:{" "}
                    {(rule.api_key_ids?.length ?? 0)
                      ? rule
                          .api_key_ids!.map(
                            (id) =>
                              apiKeys.find((key) => key.id === id)?.name ??
                              translateUi("Deleted key"),
                          )
                          .join(", ")
                      : translateUi("All keys")}
                  </p>
                  {(rule.api_key_ids ?? [])
                    .filter((id) => !apiKeys.some((key) => key.id === id))
                    .map((id) => (
                      <Button
                        key={id}
                        variant="outline"
                        disabled={disabled || !keysEditable}
                        onClick={() => removeKey(index, id)}
                      >
                        {translateUi("Remove deleted key")}
                      </Button>
                    ))}
                  {apiKeys.map((key) => (
                    <Label key={key.id} className="flex items-center gap-2">
                      <Checkbox
                        checked={rule.api_key_ids?.includes(key.id) ?? false}
                        disabled={
                          disabled ||
                          !keysEditable ||
                          (!rule.api_key_ids?.includes(key.id) &&
                            !canAddApprovalKey(rule.api_key_ids ?? [], key.id, apiKeys))
                        }
                        onCheckedChange={(checked) =>
                          checked
                            ? updateRule(index, {
                                api_key_ids: [
                                  ...(rule.api_key_ids ?? []),
                                  key.id,
                                ],
                              })
                            : removeKey(index, key.id)
                        }
                      />
                      {key.name}
                    </Label>
                  ))}
                </div>
              )}
              <div className="space-y-2">
                <span className="text-13 text-muted-foreground">
                  {translateUi("Methods")}
                  {exact && `: ${rule.methods.join(", ") || "*"}`}
                </span>
                <div className="flex flex-wrap gap-2">
                  {approvalMethods.map((method) => (
                    <Label
                      key={method}
                      className="flex items-center gap-2 text-muted-foreground"
                    >
                      <Checkbox
                        checked={rule.methods.includes(method)}
                        onCheckedChange={(checked) =>
                          toggleMethod(index, method, checked === true)
                        }
                        disabled={disabled}
                      />
                      {method}
                    </Label>
                  ))}
                </div>
              </div>

              <div className="space-y-2">
                <Label className="text-muted-foreground">
                  {translateUi("Resource pattern")}
                </Label>
                <Input
                  value={rule.resource_pattern}
                  onChange={(event) =>
                    updateRule(index, {
                      resource_pattern: event.target.value,
                    })
                  }
                  maxLength={256}
                  disabled={disabled}
                />
              </div>

              <div className="flex flex-wrap gap-3">
                {approvalVerbs.map((verb) => (
                  <Label
                    key={verb}
                    className="flex items-center gap-2 text-muted-foreground"
                  >
                    <Checkbox
                      checked={rule.verbs.includes(verb)}
                      onCheckedChange={(checked) =>
                        toggleVerb(index, verb, checked === true)
                      }
                      disabled={disabled}
                    />
                    {approvalVerbLabels[verb]}
                  </Label>
                ))}
              </div>

              <div className="flex flex-wrap gap-2">
                <Select
                  value={rule.effect}
                  disabled={exact && disabled}
                  onValueChange={(value) =>
                    updateRule(index, { effect: value as ApprovalEffect })
                  }
                >
                  <SelectTrigger className="h-8 w-[170px] text-14">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {Object.entries(effectLabels).map(([value, label]) => (
                      <SelectItem key={value} value={value}>
                        {label}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                {rule.effect === "require_approval" && (
                  <Select
                    value={rule.mode}
                    disabled={
                      (exact && disabled) || (rule.api_key_ids?.length ?? 0) > 0
                    }
                    onValueChange={(value) =>
                      updateRule(index, { mode: value as ApprovalMode })
                    }
                  >
                    <SelectTrigger className="h-8 w-[170px] text-14">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="per_request">
                        {translateUi("Per request")}
                      </SelectItem>
                      <SelectItem value="grant">
                        {translateUi("Time-based grant")}
                      </SelectItem>
                    </SelectContent>
                  </Select>
                )}
              </div>
            </div>
          ))}
        </div>
      )}

      <div className="flex flex-wrap gap-2">
        <Button
          variant="outline"
          className="h-8 text-14"
          onClick={addRule}
          disabled={disabled || draftRules.length >= 50}
        >
          <ButtonIcon>
            <Plus className="h-3.5 w-3.5" />
          </ButtonIcon>
          {translateUi("Add Rule")}
        </Button>
        <Button
          variant="primary"
          className="h-8 text-14"
          onClick={() => {
            if (!canSave) return;
            if (onSaveExact) {
              onSaveExact(draftRules, draftDefaultEffect);
            } else {
              onSave(draftRules, draftDefaultEffect ?? "auto_allow");
            }
          }}
          disabled={!canSave}
        >
          {translateUi("Save Rules")}
        </Button>
      </div>
    </div>
  );
}

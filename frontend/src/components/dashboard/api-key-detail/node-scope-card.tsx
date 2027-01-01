import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useState } from "react";
import { useUpdateApiKey } from "@/hooks/use-api-keys";
import { useNodes } from "@/hooks/use-nodes";
import { ApiError } from "@/lib/api-client";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Label } from "@/components/ui/label";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { HardDrive, Pencil } from "lucide-react";
import { toast } from "sonner";
import type { CredentialSource } from "@/schemas/orgs";
import type { NodeInfo } from "@/types/nodes";

function canScopeNodeToApiKey(
  node: NodeInfo,
  apiKeySource: CredentialSource | undefined,
): boolean {
  if (apiKeySource?.type === "org") {
    return node.owner.kind === "org" && node.owner.id === apiKeySource.org_id;
  }
  return node.owner.kind === "user" || node.owner.kind === "org";
}

export function NodeScopeCard({
  keyId,
  exactOnly = false,
  allowAllNodes,
  allowedNodeIds,
  allowedNodes,
  apiKeySource,
}: {
  readonly keyId: string;
  readonly exactOnly?: boolean;
  readonly allowAllNodes: boolean;
  readonly allowedNodeIds: readonly string[];
  readonly allowedNodes: readonly {
    readonly id: string;
    readonly name: string;
    readonly status: string;
  }[];
  readonly apiKeySource?: CredentialSource;
}) {
  useUiTranslation();
  const [editing, setEditing] = useState(false);
  const [allowAll, setAllowAll] = useState(allowAllNodes);
  const [selectedIds, setSelectedIds] =
    useState<readonly string[]>(allowedNodeIds);
  const { data: allNodes } = useNodes();
  const scopedNodes = (allNodes ?? []).filter((node) =>
    canScopeNodeToApiKey(node, apiKeySource),
  );
  const updateApiKey = useUpdateApiKey();

  function handleSave() {
    updateApiKey.mutate(
      {
        keyId,
        allow_all_nodes: allowAll,
        allowed_node_ids: allowAll ? [] : [...selectedIds],
      },
      {
        onSuccess: () => {
          toast.success(translateUi("Node scope updated"));
          setEditing(false);
        },
        onError: (err) => {
          const message =
            err instanceof ApiError ? err.message : "Failed to update scope";
          toast.error(translateErrorMessage(message));
        },
      },
    );
  }

  function handleCancel() {
    setAllowAll(allowAllNodes);
    setSelectedIds(allowedNodeIds);
    setEditing(false);
  }

  function toggleNode(nodeId: string) {
    setSelectedIds((prev) =>
      prev.includes(nodeId)
        ? prev.filter((id) => id !== nodeId)
        : [...prev, nodeId],
    );
  }

  return (
    <Card>
      <CardHeader className="pb-3">
        <div className="flex items-center gap-2">
          <HardDrive className="h-4 w-4 text-primary-text" />
          <CardTitle className="text-15">{translateUi("Node Scope")}</CardTitle>
        </div>
        <CardDescription>{translateUi("Which nodes this key can route through")}</CardDescription>
      </CardHeader>
      <CardContent className="space-y-3">
        {editing ? (
          <div className="space-y-3">
            {!exactOnly && (
              <div className="flex items-center gap-2">
                <Checkbox
                  id="allow-all-nodes"
                  checked={allowAll}
                  onCheckedChange={(checked) => setAllowAll(checked === true)}
                />
                <Label htmlFor="allow-all-nodes">{translateUi("Allow all nodes")}</Label>
              </div>
            )}

            {!allowAll && (
              <div className="space-y-2 rounded-lg border border-border p-3">
                <p className="text-13 text-muted-foreground">{translateUi("Select allowed nodes:")}</p>
                {scopedNodes.length > 0 ? (
                  scopedNodes.map((n) => (
                    <div key={n.id} className="flex items-center gap-2">
                      <Checkbox
                        id={`node-${n.id}`}
                        checked={selectedIds.includes(n.id)}
                        onCheckedChange={() => toggleNode(n.id)}
                      />
                      <Label htmlFor={`node-${n.id}`}>
                        {n.name}
                        <Badge
                          variant={
                            n.status === "online" ? "default" : "secondary"
                          }
                          className="ml-1 text-12"
                        >
                          {n.status}
                        </Badge>
                      </Label>
                    </div>
                  ))
                ) : (
                  <p className="text-13 text-muted-foreground">{translateUi("No nodes available for this key.")}</p>
                )}
              </div>
            )}

            <div className="flex justify-end gap-2">
              <Button
                variant="primary"
                onClick={handleSave}
                disabled={updateApiKey.isPending}
              >{translateUi("Save")}</Button>
              <Button variant="outline" onClick={handleCancel}>{translateUi("Cancel")}</Button>
            </div>
          </div>
        ) : (
          <div className="flex items-center justify-between">
            <div>
              {allowAllNodes ? (
                <Badge variant="secondary">{translateUi("All nodes")}</Badge>
              ) : allowedNodes.length > 0 ? (
                <div className="flex flex-wrap gap-1">
                  {allowedNodes.map((n) => (
                    <Badge key={n.id} variant="secondary" className="text-12">
                      {n.name}
                    </Badge>
                  ))}
                </div>
              ) : (
                <Badge variant="secondary">{translateUi("Direct only (no nodes)")}</Badge>
              )}
            </div>
            <Button
              size="icon"
              variant="ghost"
              className="h-6 w-6 shrink-0"
              onClick={() => setEditing(true)}
            >
              <Pencil className="h-3 w-3" />
            </Button>
          </div>
        )}
      </CardContent>
    </Card>
  );
}

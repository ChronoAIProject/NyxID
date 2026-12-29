import { useState } from "react";
import { ListTree, Network } from "lucide-react";
import { useMediaQuery } from "@/hooks/use-media-query";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { AssistantButton as Button } from "../ui/button";

export function useMapView(tree: boolean) {
  const desktop = useMediaQuery("(min-width: 768px)");
  const toggle = desktop && (tree
    ? <><Network />{t("Graph view")}</>
    : <><ListTree />{t("Tree view")}</>);
  return { outline: tree || !desktop, toggle };
}

export function useCardView() {
  const [tree, setTree] = useState(false);
  const { outline, toggle } = useMapView(tree);
  return {
    outline,
    showControls: !!toggle,
    actions: toggle && <Button variant="text" onClick={() => setTree(!tree)}>{toggle}</Button>,
  };
}

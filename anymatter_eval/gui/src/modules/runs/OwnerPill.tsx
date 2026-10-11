import { Badge } from "@/components/ui/badge";
import type { RunCard } from "../engine/types";
import { isOwnedCard } from "./live";

/// Whose run this is, as a small outline pill beside the live card's
/// info: this app's own spawn reads "owned", a terminal or agent
/// start reads "watched" — watch-only.
export function OwnerPill({ card }: { readonly card: RunCard }) {
  const owned = isOwnedCard(card);
  return (
    <Badge variant="outline" className="h-4 px-1.5 text-[10px]">
      {owned ? "owned" : "watched"}
    </Badge>
  );
}

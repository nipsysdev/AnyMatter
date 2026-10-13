import { Badge } from "@/components/ui/badge";
import type { RunCard } from "../engine/types";
import { isOwnedCard } from "./live";

/// Whose run this is, as a pill beside the live card's info: this
/// app's own spawn reads "Owned" — Stop control available — anything
/// else reads "Watched" with the owner named small beside it, and the
/// GUI never stops a run it did not spawn.
export function OwnerPill({ card }: { readonly card: RunCard }) {
  if (isOwnedCard(card)) {
    return <Badge variant="outline">Owned</Badge>;
  }
  return (
    <span className="flex items-center gap-1.5">
      <Badge variant="outline">Watched</Badge>
      <span className="text-xs text-muted-foreground">{card.owner}</span>
    </span>
  );
}

import { Badge } from "@/components/ui/badge";
import type { RunCard } from "../engine/types";
import { isOwnedCard } from "./live";

/// Whose run this is, as a pill beside the live card's info: this
/// app's own spawn reads "owned", a terminal or agent start reads
/// "watched" — watch-only.
export function OwnerPill({ card }: { readonly card: RunCard }) {
  const owned = isOwnedCard(card);
  return <Badge variant="outline">{owned ? "owned" : "watched"}</Badge>;
}

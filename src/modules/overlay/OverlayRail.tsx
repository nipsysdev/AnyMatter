import "./OverlayRail.css";

// Static icon slots for the spike rail (story #34): placeholder shapes
// only — real inbox content and interaction arrive with later stories
// (#10 re-scope). The window itself stays click-through; these are
// purely visual for now.
const SLOTS = 4;

function OverlayRail() {
  return (
    <nav className="rail" aria-label="AnyMatter rail">
      {Array.from({ length: SLOTS }, (_, i) => (
        <span
          key={i}
          className="rail-slot"
          data-slot={i + 1}
          data-accent={i === 0 ? "true" : undefined}
          role="img"
          aria-label={`Rail slot ${i + 1} (placeholder)`}
        />
      ))}
    </nav>
  );
}

export default OverlayRail;

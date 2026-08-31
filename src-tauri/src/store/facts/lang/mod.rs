//! The language seam: every language- and script-dependent judgment
//! used by fact mining lives behind [`LanguageKit`]. The mining core
//! owns only structure and arithmetic — line shapes, sighting
//! weights, promotion thresholds — while a kit supplies the words:
//! which greeting cues count, what a person's name looks like, which
//! lines are reply noise.
//!
//! Kits are provenance-stamped: [`LanguageKit::id`] flows into the
//! mining layer's model_id, so each kit's facts supersede only their
//! own rows. Changing a kit's judgments means changing its id — a kit
//! swap is a version bump that re-derives, never a silent change of
//! meaning.

pub(crate) mod fr_en;

pub(crate) use fr_en::FrEnKit;

/// One language's judgments over raw message text — the extension
/// seam for language- and script-dependent mining decisions (CJK
/// tokenization, honorific suffixes, name-shape conventions all
/// belong here, never in the mining core).
///
/// PURITY CONTRACT: implementations are deterministic and pure.
/// Arguments are plain strings, answers are plain judged values
/// (names, booleans); no I/O, no store access, no clocks, no
/// randomness — identical input yields identical output on every
/// call. Anything beyond strings-in, judgment-out is out of
/// contract. This is the load-bearing assumption for any future
/// sandboxed implementation (WASM, subprocess).
pub(crate) trait LanguageKit: Send + Sync {
    /// Stable provenance id of this kit's judgment set; it flows into
    /// the mining layer's model_id stamp, so each kit's facts
    /// supersede only rows derived under the same id. Changing
    /// judgments requires changing the id.
    fn id(&self) -> &'static str;

    /// Strip reply/forward noise lines and '>' quoting from a
    /// display-name field, leaving the name (empty when nothing
    /// name-like remains).
    fn clean_sender_display_name(&self, raw: &str) -> String;

    /// Every script opinion about whether `name` can be a person's
    /// name at `address`: token shape, capitalization, particles,
    /// honorifics, and local-part/domain echo rejection.
    fn person_name_plausible(&self, name: &str, address: &str) -> bool;

    /// The greeted name from a first-body salutation line, or None
    /// when the line greets no one extractable.
    fn salutation_name(&self, line: &str, address: &str) -> Option<String>;

    /// The sender's name from a body tail: `tail_lines` are the last
    /// non-empty, non-'>'-quoted lines in order (the core caps the
    /// window); the kit locates its own sign-off region within them
    /// and returns the first person-shaped name that region bounds,
    /// or None.
    fn signature_name(&self, tail_lines: &[&str], address: &str) -> Option<String>;
}

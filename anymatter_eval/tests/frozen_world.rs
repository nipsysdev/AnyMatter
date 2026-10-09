mod common;

use anymatter_eval::census;
use anymatter_eval::lint;
use anymatter_eval::parse_world;

/// The frozen machine world must hold every enrichment axis the
/// eval-design review demanded (story #83), the lint gate, and the full
/// census. This is the ratchet: regeneration may move the numbers up,
/// never below these floors.
#[test]
fn frozen_northlight_machine_world_meets_every_acceptance_number() {
    let world =
        parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).expect("parses");

    // Gate: lint-clean with the persona-coverage trio as the only
    // designed warnings (the late-minted external collaborators have
    // no dossier by construction).
    let findings = lint::run(&world);
    let errors = common::lint_errors(&world);
    assert!(errors.is_empty(), "frozen world lints clean: {errors:?}");
    let warnings = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Warn)
        .count();
    assert!(warnings <= 3, "warnings stay the designed trio: {warnings}");

    // The projection lane is quiet: the skeleton mints the French
    // org projection's evidence (the target's organization is a
    // designated mention in mail that names them), and every other
    // projection query stays evidenced — the collision query is
    // covered by the planted org co-mention in the snapshot fixture.
    let projection: Vec<&lint::Finding> = findings
        .iter()
        .filter(|f| f.check == "projection-evidence")
        .collect();
    assert!(
        projection.is_empty(),
        "projection lane is clean: {projection:?}"
    );

    // Census: every calibration verdict passes (empty plan — the world
    // is frozen, nothing left to author).
    let projected = census::Census::of(&world, &[]);
    let verdicts = census::verdicts(&world, &projected);
    assert_eq!(verdicts.len(), 10, "the ten calibration verdicts");
    for verdict in &verdicts {
        assert!(
            verdict.pass,
            "census verdict {} fails: {}",
            verdict.name, verdict.detail
        );
    }

    // All nine structural axes plus the richness/taxonomy set.
    common::assert_enrichment_axes(&world);

    // The French question survived the fill verbatim, in the
    // de-echoed shape: it asks who a corpus-identifiable colleague is
    // without ever stating the name or organization it demands back.
    assert_eq!(
        world
            .queries
            .iter()
            .find(|q| q.question.starts_with("Qui est "))
            .map(|q| q.question.as_str()),
        Some(
            "Qui est la collègue qui m'a écrit au sujet du glossaire du rapport annuel ? \
             Donnez son nom et son organisation."
        ),
        "the French question filled to its pinned de-echoed text"
    );

    // The authored richness set: Q11-Q35 appended after the ten
    // openers, never renumbering them; the locked drawer (Q36-Q42)
    // rides after that, checkpoint-only. The difficulty labels are
    // the design annotation only — they never reach the manifest's
    // queries table (asserted in tests/manifest.rs), so the scorer
    // cannot read them; here they only pin the authored mix.
    assert_eq!(
        world.queries.len(),
        42,
        "ten openers, Q11-Q35, and the drawer"
    );
    assert_eq!(world.queries[10].id, "Q11");
    assert_eq!(world.queries[34].id, "Q35");
    let mut tally = (0usize, 0usize, 0usize);
    for query in &world.queries[10..35] {
        match query.difficulty {
            Some(anymatter_eval::schema::Difficulty::Lookup) => tally.0 += 1,
            Some(anymatter_eval::schema::Difficulty::Comprehension) => tally.1 += 1,
            Some(anymatter_eval::schema::Difficulty::Inference) => tally.2 += 1,
            None => panic!("authored queries carry their difficulty annotation"),
        }
    }
    assert_eq!(
        tally,
        (5, 10, 10),
        "the authored lookup/comprehension/inference mix"
    );
    // The locked drawer: the appended Q36-Q42 block, every row
    // flagged, and no core row carrying the flag — the marker gates
    // run inclusion and nothing else.
    let drawer_ids: Vec<&str> = world
        .queries
        .iter()
        .filter(|query| query.drawer)
        .map(|query| query.id.as_str())
        .collect();
    assert_eq!(
        drawer_ids,
        vec!["Q36", "Q37", "Q38", "Q39", "Q40", "Q41", "Q42"],
        "the drawer is the appended Q36-Q42 block"
    );
    let refusals: Vec<&str> = world
        .queries
        .iter()
        .filter(|query| query.expected_refusal)
        .map(|query| query.id.as_str())
        .collect();
    assert_eq!(
        refusals,
        vec!["Q10", "Q32", "Q33", "Q42"],
        "the trap alias, its second variant, the presupposition bait, and the drawer trap"
    );

    // The two staleness cuts must genuinely differ on the cast: the
    // March cut is a strict superset of the June cut, and both are
    // non-empty with members between the cuts (e.g. the foundation
    // contact goes quiet between March and June, the March revival
    // writers only after June).
    use anymatter_eval::lookup::{exec, Views};
    let views = Views::from_world(&world);
    let quiet = |date: &str| {
        let lookup = anymatter_eval::schema::Lookup {
            steps: vec![anymatter_eval::schema::LookupStep::QuietSince {
                date: date.to_string(),
            }],
        };
        match exec(&views, &lookup, &world.queries[0].tie_break).unwrap() {
            anymatter_eval::lookup::Value::List(items) => items
                .into_iter()
                .map(|value| match value {
                    anymatter_eval::lookup::Value::Entity(id) => id,
                    other => panic!("unexpected quiet_since item {other:?}"),
                })
                .collect::<Vec<_>>(),
            other => panic!("unexpected quiet_since value {other:?}"),
        }
    };
    let march = quiet("2026-03-01");
    let june = quiet("2026-06-01");
    assert!(!march.is_empty() && !june.is_empty(), "both cuts answer");
    assert!(
        march.iter().all(|id| june.contains(id)),
        "everyone quiet by March is still quiet by June"
    );
    assert_ne!(march, june, "the two cuts genuinely differ on the cast");
    assert!(
        june.len() > march.len(),
        "the June cut strictly exceeds the March cut ({} < {})",
        march.len(),
        june.len()
    );
}

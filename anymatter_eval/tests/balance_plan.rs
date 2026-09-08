use anymatter_eval::census::{self, Census, PlanLine};
use anymatter_eval::expand::balance_plan;
use anymatter_eval::parse_world;

const LAW_PARTIAL: &str = include_str!("fixtures/law-partial.yaml");

fn line(address: &str, class: &str, count: u64) -> PlanLine {
    PlanLine {
        address: address.to_string(),
        class: class.to_string(),
        count,
    }
}

fn verdict_names(world: &anymatter_eval::schema::World, lines: &[PlanLine]) -> Vec<String> {
    let census = Census::of(world, lines);
    census::verdicts(world, &census)
        .into_iter()
        .filter(|v| !v.pass)
        .map(|v| format!("{}: {}", v.name, v.detail))
        .collect()
}

#[test]
fn balancer_closes_a_once_share_heavy_plan_on_the_real_checkpoint() {
    let world = parse_world(LAW_PARTIAL).expect("law checkpoint parses");
    // Representative model plan: heavy on one-off humans, light on
    // recurring senders — the exact shape the live run kept rejecting.
    let plan = vec![
        line("notifications@portaildroit.gc.ca", "transactional", 3),
        line("notifications@banquenord.ca", "transactional", 4),
        line("infolettre@droitmtl.ca", "newsletter", 2),
        line("billing@dossierpro.io", "transactional", 2),
        line("codes@portaildroit.gc.ca", "transactional", 2),
        line("kenji.kobayashi@gmail.com", "personal", 1),
        line("marie.tremblay.78@videotron.ca", "personal", 1),
        line("m.tremblay@bernierlavoie.ca", "personal", 1),
        line("claire.nkemelu@outlook.com", "personal", 1),
        line("recruteur@talentjuridique.ca", "personal", 1),
        line("voisin@mileend.ca", "personal", 1),
        line("photographe@studiolumen.ca", "personal", 1),
        line("coach@arene.ca", "personal", 1),
        line("notaire2@bernierlavoie.ca", "personal", 1),
        line("etudiant@uml.ca", "personal", 1),
        line("journaliste@presse.ca", "personal", 1),
        line("cousin@famille.ca", "personal", 1),
        line("caterer@buffet.ca", "personal", 1),
        line("agent@immo.ca", "personal", 1),
        line("dentiste@clinique.ca", "personal", 1),
        line("prof@ecolesecondaire.ca", "calendar", 1),
        line("comite@barreau.ca", "calendar", 1),
        line("phishing@freemail.ca", "notification", 1),
        line("promos@winall.ca", "notification", 1),
        line("domaines@registrar.ca", "notification", 1),
    ];

    let before = verdict_names(&world, &plan);
    assert!(
        before
            .iter()
            .any(|v| v.starts_with("senders_appearing_once")),
        "the fixture plan must reproduce the once-share failure, got: {before:?}"
    );

    let balanced = balance_plan(&world, plan);
    let after = verdict_names(&world, &balanced);
    assert!(
        after.is_empty(),
        "balanced plan must pass every census verdict, still failing: {after:#?}"
    );
}

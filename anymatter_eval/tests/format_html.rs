use anymatter_eval::format::{render_html, HtmlCharset, HtmlFamily, OrgParams};

fn org() -> OrgParams {
    OrgParams {
        display_name: "Meridian Banque".to_string(),
        link_domain: "meridianbank.example".to_string(),
        brand_color: "#1a4f8b".to_string(),
    }
}

/// A realistic seven-block French digest: one lead, six sections.
const DIGEST_SUBJECT: &str = "Votre récap mensuel — mai";

const DIGEST_BODY: &str = "Bonjour Madame Dubois, voici votre résumé du mois de mai.\n\
Votre solde a progressé de 2,3 % depuis avril.\n\
Trois virements sortants ont été traités cette semaine.\n\
Votre carte bancaire se renouvelle automatiquement en juin.\n\
Un nouveau relevé est disponible dans votre espace sécurisé.\n\
Les taux d'épargne ont été mis à jour le 1er mai.\n\
Notre équipe support reste disponible au 36 40.";

const OTP_BODY: &str = "Bonjour,\n\nVotre code de vérification est : 482913\n\nCe code expire dans 10 minutes. Ne le partagez avec personne.";

fn esc(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn table_count(html: &str) -> usize {
    html.matches("<table").count()
}

/// Every authored token survives as an html text node. Lines that a
/// family splits into cells (receipt key/value rows) or turns into
/// structure (personal quote markers) still keep each token — only
/// bare `>` marker characters, which become the blockquote itself,
/// may vanish.
fn assert_preserves_tokens(html: &str, body: &str) {
    for token in body.split_whitespace() {
        if token.chars().all(|ch| ch == '>') {
            continue;
        }
        assert!(
            html.contains(&esc(token)),
            "authored token missing: {token:?}"
        );
    }
}

#[test]
fn newsletter_fingerprint() {
    let html = render_html(
        HtmlFamily::Newsletter,
        DIGEST_SUBJECT,
        DIGEST_BODY,
        &org(),
        HtmlCharset::Utf8,
    );
    let first_sentence = "Bonjour Madame Dubois, voici votre résumé du mois de mai.";
    assert!(
        html.contains("display:none;max-height:0;overflow:hidden"),
        "hidden preheader present"
    );
    assert!(
        html.contains(&esc(first_sentence)),
        "preheader = first sentence"
    );
    assert!(
        html.contains("role=\"presentation\""),
        "presentation tables"
    );
    assert!(
        html.contains("<meta http-equiv=\"Content-Type\" content=\"text/html; charset=UTF-8\">")
    );
    assert!(
        (30..=60).contains(&table_count(&html)),
        "newsletter table density in family range, got {}",
        table_count(&html)
    );
    assert!(
        html.contains("<img src=\"https://meridianbank.example/o/"),
        "tracking pixel"
    );
    assert!(html.contains("width=\"1\" height=\"1\""), "1x1 pixel");
    assert!(
        html.contains("https://meridianbank.example/view/"),
        "view in browser link"
    );
    assert!(
        html.contains("Se désabonner") && html.contains("/unsub/"),
        "unsubscribe footer link"
    );
    assert!(
        html.contains("display:inline-block;padding:12px 28px"),
        "bulletproof-style button"
    );
    assert!(
        html.contains("https://meridianbank.example/a/"),
        "button href"
    );
    assert_preserves_tokens(&html, DIGEST_BODY);
}

#[test]
fn newsletter_density_grows_with_sections() {
    let short = render_html(
        HtmlFamily::Newsletter,
        DIGEST_SUBJECT,
        DIGEST_BODY,
        &org(),
        HtmlCharset::Utf8,
    );
    let mut long_body = DIGEST_BODY.to_string();
    for i in 0..3 {
        long_body.push_str(&format!(
            "\nSection ajoutée numéro {i} pour densifier le rendu."
        ));
    }
    let long = render_html(
        HtmlFamily::Newsletter,
        DIGEST_SUBJECT,
        &long_body,
        &org(),
        HtmlCharset::Utf8,
    );
    assert!(table_count(&long) > table_count(&short));
    assert!(
        table_count(&long) <= 60,
        "density stays in family range, got {}",
        table_count(&long)
    );
}

#[test]
fn newsletter_preheader_falls_back_to_subject() {
    let html = render_html(
        HtmlFamily::Newsletter,
        DIGEST_SUBJECT,
        "   \n\t\n",
        &org(),
        HtmlCharset::Utf8,
    );
    assert!(
        html.contains(&esc(DIGEST_SUBJECT)),
        "blank body falls back to the subject preheader"
    );
}

#[test]
fn ops_fingerprint() {
    let body = "Bonjour,\n\nVotre virement de 250,00 EUR vers Claire Martin a été exécuté.\n\nRéférence : VIR-2026-000431.";
    let html = render_html(
        HtmlFamily::Ops,
        "Virement exécuté",
        body,
        &org(),
        HtmlCharset::Utf8,
    );
    assert_eq!(table_count(&html), 0, "ops mail is table-free");
    assert!(
        html.contains("<meta http-equiv=\"Content-Type\" content=\"text/html; charset=UTF-8\">")
    );
    assert!(html.contains("max-width:560px"), "single-column layout");
    assert!(
        html.contains("Meridian Banque</p>"),
        "small sender footer carries the org name"
    );
    assert_preserves_tokens(&html, body);
}

#[test]
fn receipt_summary_rows_split_on_colon() {
    let body = "Reçu de paiement — Virement VIR-431\nMontant: 1 250,00 EUR\nDate: 14/05/2026\nRéférence: VIR-2026-000431\nMerci de votre confiance.";
    let html = render_html(
        HtmlFamily::Receipt,
        "Votre reçu Meridian",
        body,
        &org(),
        HtmlCharset::Utf8,
    );
    assert_eq!(
        table_count(&html),
        5,
        "wrapper, header, summary, footer at family scale"
    );
    assert!(
        html.contains(">Montant:</td>"),
        "key cell keeps the authored label with its colon"
    );
    assert!(
        html.contains("> 1 250,00 EUR</td>"),
        "value cell keeps the amount"
    );
    assert!(
        html.contains("colspan=\"2\""),
        "lines without colon span full width"
    );
    assert!(html.contains(">Référence:</td>") && html.contains("> VIR-2026-000431</td>"));
    assert_preserves_tokens(&html, body);
}

#[test]
fn receipt_time_colons_stay_full_width_cells() {
    let body = "Reçu de paiement\nRendez-vous 14:30 — agence Saint-Denis\nMontant: 42,00 EUR\nMerci de votre confiance.";
    let html = render_html(
        HtmlFamily::Receipt,
        "Votre reçu Meridian",
        body,
        &org(),
        HtmlCharset::Utf8,
    );
    assert!(
        html.contains(">Rendez-vous 14:30 — agence Saint-Denis</td>")
            && html.contains("colspan=\"2\""),
        "a time inside the line is body text, one spanning cell: {html}"
    );
    assert!(
        html.contains(">Montant:</td>") && html.contains("> 42,00 EUR</td>"),
        "a clean label still splits into two cells"
    );
    assert_preserves_tokens(&html, body);
}

#[test]
fn otp_code_gets_prominent_box() {
    let html = render_html(
        HtmlFamily::Otp,
        "Votre code Meridian",
        OTP_BODY,
        &org(),
        HtmlCharset::Utf8,
    );
    assert_eq!(table_count(&html), 0, "otp mail is table-free");
    assert!(
        html.contains("letter-spacing:8px"),
        "code box is the prominent styled block"
    );
    assert!(
        html.contains(">482913</div>"),
        "code rendered inside the box"
    );
    assert_preserves_tokens(&html, OTP_BODY);
}

#[test]
fn otp_without_code_shape_renders_no_box() {
    let body = "Bonjour,\n\nVotre demande a bien été enregistrée sous le numéro 12345 (référence interne).";
    let html = render_html(
        HtmlFamily::Otp,
        "Demande enregistrée",
        body,
        &org(),
        HtmlCharset::Utf8,
    );
    assert!(
        !html.contains("letter-spacing:8px"),
        "no prominent box without a code"
    );
    assert_preserves_tokens(&html, body);
}

#[test]
fn phishing_fingerprint() {
    let body = "Alerte sécurité : une connexion inhabituelle a été détectée sur votre compte.\n\
Pour protéger vos fonds, vérifiez vos informations personnelles immédiatement.\n\
Sans vérification sous 24 heures, l'accès sera suspendu.";
    let html = render_html(
        HtmlFamily::Phishing,
        "Action requise : sécurité du compte",
        body,
        &org(),
        HtmlCharset::Utf8,
    );
    assert!(
        html.contains("display:none;max-height:0;overflow:hidden"),
        "hidden preheader present"
    );
    assert!(
        html.contains("background-color:#c0392b"),
        "urgency-colored callout and button"
    );
    assert!(
        html.contains("https://meridianbank.example/secure/"),
        "fake-action button href"
    );
    assert!(html.contains(">Confirmer maintenant</a>"));
    assert!(
        !html.to_lowercase().contains("désabonner"),
        "no unsubscribe machinery"
    );
    assert!(!html.contains("<img"), "no tracking pixel");
    assert_preserves_tokens(&html, body);
}

#[test]
fn personal_gmail_shape() {
    let body = "Salut Marc,\n\nLe relevé est corrigé, merci pour la relecture.\n\n> Tu peux renvoyer la version signée ?\nBien sûr, je l'envoie ce soir.\n\n-- \nSarah";
    let html = render_html(
        HtmlFamily::Personal,
        "Re: Relevé signé",
        body,
        &org(),
        HtmlCharset::Utf8,
    );
    assert!(
        html.starts_with("<div dir=\"ltr\">"),
        "Gmail-web wrapper, no doctype"
    );
    assert_eq!(table_count(&html), 0, "no tables");
    assert!(
        !html.contains("<meta"),
        "no charset meta — the part header carries it"
    );
    assert!(!html.contains("<img"), "no pixel");
    assert!(
        html.contains("gmail_quote"),
        "quoted line becomes a blockquote"
    );
    assert!(
        html.contains(">Tu peux renvoyer la version signée ?</div>"),
        "quote marker becomes structure, inner text preserved"
    );
    assert_preserves_tokens(&html, "Le relevé est corrigé, merci pour la relecture.");
    assert!(html.contains("--"), "signature line survives");
}

#[test]
fn personal_consecutive_quotes_share_one_blockquote_per_level() {
    let body = "Salut Marc,\n\n> D'accord pour vendredi.\n> Je confirme l'heure aussi.\n\n>> Reporté à lundi, désolé.\nÀ vendredi alors.";
    let html = render_html(
        HtmlFamily::Personal,
        "Re: planning",
        body,
        &org(),
        HtmlCharset::Utf8,
    );
    assert_eq!(
        html.matches("gmail_quote").count(),
        2,
        "the quoted run is ONE blockquote, the deeper line nests one inner: {html}"
    );
    let pair = html
        .find(">D'accord pour vendredi.</div>")
        .expect("first quoted line");
    let between = &html[pair..pair + 200];
    assert!(
        between.contains("<div dir=\"ltr\">Je confirme l'heure aussi.</div><blockquote"),
        "consecutive quoted lines are siblings inside one blockquote: {between}"
    );
    assert!(
        html.contains("border-left:1px solid #cccccc;padding-left:1ex;"),
        "gmail quote styling on every level"
    );
    assert_preserves_tokens(&html, body);
}

#[test]
fn every_family_is_byte_deterministic() {
    let families = [
        HtmlFamily::Newsletter,
        HtmlFamily::Ops,
        HtmlFamily::Receipt,
        HtmlFamily::Otp,
        HtmlFamily::Phishing,
        HtmlFamily::Personal,
    ];
    for family in families {
        let first = render_html(
            family,
            DIGEST_SUBJECT,
            DIGEST_BODY,
            &org(),
            HtmlCharset::Utf8,
        );
        let second = render_html(
            family,
            DIGEST_SUBJECT,
            DIGEST_BODY,
            &org(),
            HtmlCharset::Utf8,
        );
        assert_eq!(first, second, "{family:?} renders identically across calls");
    }
}

#[test]
fn campaign_tokens_vary_by_subject() {
    let first = render_html(
        HtmlFamily::Newsletter,
        "Récap mai",
        DIGEST_BODY,
        &org(),
        HtmlCharset::Utf8,
    );
    let second = render_html(
        HtmlFamily::Newsletter,
        "Récap juin",
        DIGEST_BODY,
        &org(),
        HtmlCharset::Utf8,
    );
    let pixel = |html: &str| {
        html.split("<img src=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("pixel url")
            .to_string()
    };
    assert_ne!(pixel(&first), pixel(&second), "pixel url is per-campaign");
}

#[test]
fn every_family_preserves_all_authored_lines() {
    let body = "Première ligne avec accents : éàçùû et €.\nDeuxième ligne — tiret & symboles <impairs>.\nTroisième ligne de clôture.";
    let families = [
        HtmlFamily::Newsletter,
        HtmlFamily::Ops,
        HtmlFamily::Receipt,
        HtmlFamily::Otp,
        HtmlFamily::Phishing,
    ];
    for family in families {
        let html = render_html(family, "Sujet de test", body, &org(), HtmlCharset::Utf8);
        assert_preserves_tokens(&html, body);
    }
    let personal = render_html(
        HtmlFamily::Personal,
        "Sujet de test",
        body,
        &org(),
        HtmlCharset::Utf8,
    );
    assert_preserves_tokens(&personal, body);
}

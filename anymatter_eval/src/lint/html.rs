use super::{error, Ctx, Finding};

/// The per-org HTML dressing config (story #151): structural checks
/// only — the field is Option-typed so absence cannot violate.
pub fn check(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    for org in &ctx.world.cast.organizations {
        let Some(shape) = &org.html_shape else {
            continue;
        };
        // The windows-1252 charset is D1-scoped to the html-only
        // subset: a two-format mail's plain part stays us-ascii/utf-8,
        // so dressing it 1252 would mislabel the part pair.
        if shape.charset == crate::schema::HtmlShapeCharset::Windows1252
            && shape.mode == crate::schema::HtmlMode::Alternative
        {
            findings.push(error(
                "html-charset-alternative",
                org.id.clone(),
                "windows-1252 charset is allowed only inside the html-only subset; \
                 an alternative-mode shape carries it onto the plain-part pair"
                    .to_string(),
            ));
        }
    }
    findings
}

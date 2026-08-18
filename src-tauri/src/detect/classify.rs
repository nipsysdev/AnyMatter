//! Pure bundle-id classification for the detector: which frontmost apps are
//! email-client candidates, plus the Gmail window-title heuristic applied to
//! browser window titles. No unsafe, no FFI.

use super::MailKind;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ClientKind {
    AppleMail,
    Outlook,
    /// Third-party native mail clients — detected directly by bundle id,
    /// same as AppleMail/Outlook (no title heuristic needed).
    MailClient,
    Browser,
}

impl ClientKind {
    /// The wire kind for a native-client variant (Browser maps conditionally
    /// via the Gmail heuristic, not here).
    pub(super) fn mail_kind(&self) -> MailKind {
        match self {
            ClientKind::AppleMail => MailKind::AppleMail,
            ClientKind::Outlook => MailKind::Outlook,
            ClientKind::MailClient => MailKind::MailClient,
            ClientKind::Browser => MailKind::GmailBrowser,
        }
    }
}

/// macOS browsers whose window title reflects the active tab's page title
/// (Chromium family inherits this; Firefox/Safari verified, DDG/Orion
/// WebKit-assumed). All are candidates for the Gmail title heuristic.
const BROWSER_BUNDLE_IDS: &[&str] = &[
    "com.apple.Safari",
    "com.google.Chrome",
    "org.chromium.Chromium",
    "com.microsoft.edgemac",
    "com.brave.Browser",
    "company.thebrowser.Browser", // Arc
    "org.mozilla.firefox",
    "com.operasoftware.Opera",
    "com.operasoftware.OperaGX",
    "com.vivaldi.Vivaldi",
    "com.duckduckgo.macos.browser",
    "com.kagi.kagimacOS", // Orion
];

/// Third-party native mail clients (verified active 2026-08-18 via
/// appcatalog.cloud + Apple's iTunes lookup; source table in the
/// macos-ax-window-detection skill). Spark ships TWO ids (direct download +
/// Mac App Store variant); Airmail never churned — v26.x still uses the
/// original id; Outlook's "New Outlook" is a toggle inside the same bundle.
/// Excluded as discontinued/stale: Newton, Postbox, Edison (desktop), Mail
/// Pilot, Unibox, Airmail-for-Business.
const MAIL_CLIENT_BUNDLE_IDS: &[&str] = &[
    "com.emclient.mail.client",
    "com.freron.MailMate",
    "com.hey.app.desktop",
    "com.mimestream.Mimestream",
    "com.missiveapp.osx",
    "com.readdle.SparkDesktop",
    "com.readdle.SparkDesktop.appstore",
    "com.readdle.smartemail-Mac", // Spark Classic (2.x, still maintained)
    "com.superhuman.electron",
    "com.tencent.Foxmail",
    "io.canarymail.mac",
    "it.bloop.airmail2",
    "me.blueone.mac",
    "org.mozilla.thunderbird",
];

/// Bundle-id classification. Browsers need a second (AX title) check to tell
/// whether the frontmost window is actually Gmail.
pub(super) fn classify(bundle_id: &str) -> Option<ClientKind> {
    match bundle_id {
        "com.apple.mail" => Some(ClientKind::AppleMail),
        "com.microsoft.Outlook" => Some(ClientKind::Outlook),
        id if MAIL_CLIENT_BUNDLE_IDS.contains(&id) => Some(ClientKind::MailClient),
        id if BROWSER_BUNDLE_IDS.contains(&id) => Some(ClientKind::Browser),
        _ => None,
    }
}

pub(super) fn is_gmail(title: &str) -> bool {
    title.contains("Gmail") || (title.contains("Inbox") && title.contains('@'))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- classify ----

    #[test]
    fn classify_recognizes_every_browser_bundle_id() {
        for id in BROWSER_BUNDLE_IDS {
            assert_eq!(classify(id), Some(ClientKind::Browser), "{id}");
        }
    }

    #[test]
    fn classify_recognizes_native_mail_clients() {
        assert_eq!(classify("com.apple.mail"), Some(ClientKind::AppleMail));
        assert_eq!(classify("com.microsoft.Outlook"), Some(ClientKind::Outlook));
    }

    #[test]
    fn classify_recognizes_every_third_party_mail_client() {
        for id in MAIL_CLIENT_BUNDLE_IDS {
            assert_eq!(classify(id), Some(ClientKind::MailClient), "{id}");
        }
        // Spark's two distribution ids both match.
        assert_eq!(
            classify("com.readdle.SparkDesktop"),
            Some(ClientKind::MailClient)
        );
        assert_eq!(
            classify("com.readdle.SparkDesktop.appstore"),
            Some(ClientKind::MailClient)
        );
        // Discontinued clients are NOT in the table.
        assert_eq!(classify("com.cloudmagic.mac"), None); // Newton
        assert_eq!(classify("com.postbox-inc.postbox"), None); // Postbox
    }

    #[test]
    fn native_client_kinds_map_to_wire_kinds() {
        assert_eq!(ClientKind::AppleMail.mail_kind(), MailKind::AppleMail);
        assert_eq!(ClientKind::Outlook.mail_kind(), MailKind::Outlook);
        assert_eq!(ClientKind::MailClient.mail_kind(), MailKind::MailClient);
    }

    #[test]
    fn classify_rejects_unknown_bundle_ids() {
        assert_eq!(classify("com.apple.finder"), None);
        // Bundle-id matching is exact, not prefix-based: Nightly's distinct
        // id is not the release browser's id.
        assert_eq!(classify("org.mozilla.firefox.nightly"), None);
    }

    // ---- is_gmail ----

    #[test]
    fn gmail_title_heuristic() {
        let positive = [
            "Inbox (5) - user@gmail.com - Gmail",
            "Gmail - user@gmail.com",
            "(3) Gmail",
            "Promotions (2) - user@gmail.com - Gmail",
            // Logged-out landing page contains "Gmail" — accepted for now
            // behavior (known false positive).
            "Gmail - Email from Google",
            // Second disjunct: Inbox + local-part without the word Gmail.
            "Inbox (3) - user@corp.example.com",
        ];
        for title in positive {
            assert!(is_gmail(title), "expected positive: {title}");
        }
        let negative = ["Start Page", "New Tab - Chromium"];
        for title in negative {
            assert!(!is_gmail(title), "expected negative: {title}");
        }
    }
}

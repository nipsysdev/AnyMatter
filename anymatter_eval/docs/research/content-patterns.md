# Content patterns for the synthetic inbox (eval scenario #83)

Reference patterns and calibration numbers for authoring the fictional ~10-person design studio inbox.
All names/domains are fictional (example.com / studio-fictional names). No real persons quoted.
Every section ends with "Scenario hooks" — how the pattern feeds the studio world file.

---

## 1. OTP / verification emails

**Length & shape.** Shortest category in any inbox: subject + 1–3 sentence body + code on its own line + expiry line + security footer. Total plain-text body usually under 60 words.

**Code formats.**
- 6-digit numeric is the dominant real-world format (Clerk: "randomly generated 6-digit code that the user manually types" — https://clerk.com/blog/how-we-roll-email-verification). 4-digit and 8-digit exist; alphanumeric is the exception, used by security products.
- Grouping: render as `123 456` or `123-456`; one practitioner source claims grouping "reduces user input errors by approximately 18%" (blog-grade number — https://smartsmssolutions.com/resources/blog/sms-templates/business-message-templates/how-to-create-effective-otp-messages-templates-best-practices). Some generators also exclude ambiguous digits 0/1 (https://randomnr.com/otp-code-generator/, https://elysiatools.com/en/tools/otp-generator).

**Expiry phrasings (verbatim patterns).**
- "This code expires in 10 minutes."
- "This OTP is valid for 10 minutes from the receipt of this email." (https://www.maestrolabs.com/email-templates/3-powerful-otp-email-templates-examples)
- Countdown shown in UI, stated flatly in email text.
- Common validity windows: 5 / 10 / 15 / 30 minutes.

**"Didn't request this" footer phrasings.**
- "If you didn't request this code, you can safely ignore this email." — Microsoft, verbatim across its single-use-code mails (https://learn.microsoft.com/en-us/answers/questions/4666987/im-getting-a-lot-of-unrequested-verification-codes)
- Escalating variant: "If you did not request this code, someone may be trying to access your account — change your password immediately."
- Microsoft body shape: "Hi {address}. We received your request for a single-use code to use with your Microsoft account. Your single-use code is: {code}. If you didn't request this code, you can safely ignore this email."

**Sender address conventions.** `no-reply@` (still common), `security@`, `account-security@`, `noreply@`; display name "X Security" or "X on behalf of". Best-practice sources push back on no-reply but it remains the majority pattern for OTP specifically.

**Subject-line conventions.**
- Noun phrase: "Your verification code" / "Your security code" / "Microsoft account security code".
- Code-in-subject (used by large consumer senders): "{code} is your code", "{code} is your Facebook confirmation code", "Slack: {code} is your Slack code". Code-first subject makes the inbox row itself the OTP delivery — deliberate pattern, worth including in the world.
- Friendly wrapper variant: "Let's verify your email, {Name}!" (maestrolabs).

**Scenario hooks.** The studio's password manager ("Havenlock") sends a 6-digit grouped code, `no-reply@`, code also in subject, 10-minute expiry, didn't-request footer. A late-night OTP the protagonist didn't request is a ready-made eval signal (credential-stuffing beat, no PII needed).

---

## 2. Transactional receipts / order confirmations

**Canonical structure (anatomy from SocketLabs — https://www.socketlabs.com/blog/effective-transactional-email-design-the-anatomy-of-a-receipt-email/):**
1. Subject: "Your receipt from {Company}" — short, no order number (order numbers "only make the subject line hard to read"; offload to preheader).
2. Preheader: amount, product name, card last-4 — details that don't fit the subject.
3. From: `{Company Name} Billing <billing@…>`.
4. Personalized opener naming the product purchased.
5. Line-item table: Order/receipt ID · Date · Product name + short description · per-item amount · **Total**.
6. Statement-descriptor clarification: how the charge appears on the card statement + last-4 digits (chargeback prevention).
7. Help block directly below line items ("Questions about this order? Just reply, or …").
8. "Download PDF" button (B2B receipts get printed).
9. Optional cross-sell block (see hybrid below).
10. Footer: physical address (not legally required for transactional under CAN-SPAM, but expected; non-US anti-spam laws restrict promo content in transactional mail).

**Subject conventions for order/shipping mails.**
- "Order #10248 confirmed" / "Your order #8411 has shipped" / "Shipping update for Order #8411" (Mailchimp: https://mailchimp.com/resources/shipping-confirmation-emails/)
- "Your order has shipped!" (https://www.mailersend.com/blog/shipping-emails, https://www.sequenzy.com/blog/shipping-notification-email-templates)
- Receipts: "Your receipt from {business}" (Stripe pattern — receipts auto-sent when `receipt_email` is set, live mode only: https://docs.stripe.com/receipts, https://stripe.com/en-NL/blog/email-receipts).

**VAT line (EU receipts).** Items table, then subtotal → "VAT (20%) … £8.40" → total; B2B receipts add seller VAT number and reverse-charge note ("VAT reversed charged — customer accounts for VAT"). Stripe prebuilt receipts include card-network-required fields (https://docs.stripe.com/terminal/features/receipts).

**Receipt + marketing-footer hybrid (classic ESP pattern).** Receipt content on top (5–8 lines), then a visual break and an appended promotional block: "P.S. Save 10% on your next order with code THANKS10", recommended products, or a coupon banner; below it the standard ESP footer (unsubscribe link, physical address, "You're receiving this because you made a purchase at …"). CAN-SPAM permits "some promotional content" within transactional messages while other jurisdictions "strictly prohibit" it (SocketLabs, above) — so in the world file, make the hybrid come from US-vendor receipts and keep EU-vendor receipts promo-free.

**Scenario hooks.** Studio's bank "Meridian" receipt should follow structure 1–10 minus cross-sell. Software vendor receipts (US SaaS) get the hybrid: Stripe-style receipt + "P.S." promo block + ESP footer. Two shapes from two vendors = a classifier-relevant contrast pair.

---

## 3. Notification digests vs individual notifications (same sender)

**GitHub individual notifications (documented, https://docs.github.com/en/subscriptions-and-notifications/reference/email-notification-headers):**
- From is always `notifications@github.com`; the `To:` connects to the thread (replying posts a comment); you are `Cc:`-ed with the *reason* as a `@noreply.github.com` suffix: `assign`, `author`, `ci_activity`, `comment`, `manual`, `mention`, `push`, `review_requested`, `security_alert`, `state_change`, `subscribed`, `team_mention`, `your_activity`.
- `List-Id:` format `OWNER/REPOSITORY <REPOSITORY.OWNER.github.com>`.
- Subjects: `[owner/repo] Issue title` on creation; `Re: [owner/repo] Issue title (#12)` in-thread (follow-ups get `Re:` prepended — https://github.com/orgs/community/discussions/146228). Org-heavy prefixes are a known complaint (stakeholders want the issue title first — https://github.com/orgs/community/discussions/71908).
- Multipart HTML+plain; Markdown, @mentions, emoji preserved; replies strip emails to `***@***.***` and `>`-quoted signatures; max 65,530 chars per email reply (https://docs.github.com/en/account-and-profile/managing-subscriptions-and-notifications-on-github/setting-up-notifications/configuring-notifications).

**Digest conventions.** Slack offers immediate per-message emails vs daily/weekly digests that "summarize activity within your selected channels" (https://www.squidly.ink/articles/slack-email-notifications-master-optimize-troubleshoot, https://frontdeskchat.com/books/slack/access-your-account/update-email-subscription-slack/). Figma: weekly digest of community activity (https://help.figma.com/hc/en-us/articles/360039813234-Manage-your-notification-preferences). Tettra: daily/weekly digest (https://support.tettra.com/account-management/daily-and-weekly-digest-email).

**Differentiation levers (steal these for one sender playing both roles):**
- Verbs in individual mails: "mentioned you", "requested your review", "assigned you", "You were added to…", "{name} commented on…".
- Digest subject: "This week in {product}" / "Here's what you missed" / "Your {workspace} digest — {n} updates".
- Digest body: grouped-by-source bullet list, counts ("12 tasks moved, 3 mentions"), single "View all notifications" CTA, sent from same `notifications@` with List-Unsubscribe.
- Individual mails are event-verbatim (quote the triggering content); digests are summaries (no full quotes).

**Scenario hooks.** The studio's project tool ("Northbeam") plays both roles: per-event mails from `notifications@northbeam.app` with reason verbs + a Monday-morning weekly digest from the same address. Great single-sender/dual-shape test for extraction.

---

## 4. DSN bounce messages (RFC 3464 as seen in real mail)

**Wire format.** Top-level `multipart/report; report-type=delivery-status` with exactly: (1) human-readable explanation, (2) `message/delivery-status` machine block, (3) optionally the returned original message as `message/rfc822`. Envelope sender is null (`MAIL FROM:<>`); `From:` SHOULD be the reporting site's maintainer, e.g. Postmaster / MAILER-DAEMON (RFC 3464 §2 — https://www.rfc-editor.org/rfc/rfc3464.txt).

**Subject conventions (real-world).**
- Postfix: `Undelivered Mail Returned to Sender` (https://www.postfix.org/bounce.5.html)
- sendmail lineage: `Returned mail: User unknown`, `Returned mail: Cannot send message for 5 days` (RFC 3464 App. E examples).

**Human-readable part, verbatim templates.**
- Postfix failure template: From: `MAILER-DAEMON (Mail Delivery System)`; body opens "This is the mail system at host $myhostname. I'm sorry to have to inform you that your message could not be delivered to one or more recipients. It's attached below." plus "For further assistance, please send mail to postmaster. If you do so, please include this problem report." (https://www.postfix.org/bounce.5.html, https://manpages.ubuntu.com/manpages/trusty/man5/bounce.5.html)
- sendmail-style transcript (RFC example, anonymized): "The original message was received at {date} from {client}" / "----- The following addresses had delivery problems -----" / "----- Transcript of session follows -----" / "… Deferred: Connection timed out with {host}." / "Message could not be delivered for 5 days" / "Message will be deleted from queue".

**Machine block (per-message then per-recipient, blank-line separated):**
```
Reporting-MTA: dns; mail.example.com

Final-Recipient: rfc822;gone@client-domain.example
Action: failed
Status: 5.1.1
Diagnostic-Code: smtp; 550 5.1.1 <gone@client-domain.example>:
 User unknown
Last-Attempt-Date: Tue, 8 Sep 2026 09:14:02 +0000
```
- Action values: `failed` / `delayed` / `delivered` / `relayed` / `expanded`. Status classes: 5.x.x permanent (5.1.1 user unknown, 5.2.2 mailbox full, 5.4.4 host not found), 4.x.x temporary (4.4.1 timeout) — delayed DSNs say delivery continues, `Will-Retry-Until:` gives the abandon date.
- Multi-recipient DSNs repeat per-recipient blocks; delayed and failed recipients can appear in one DSN.

**Scenario hooks.** Studio newsletter send → one recipient's old client domain is dead: generate a Postfix-style DSN in the inbox (opener line, transcript, machine block, quoted original). A *delayed* (4.x.x) DSN a day later is a second, subtler specimen. Model must extract "which address failed and why" — the whole eval point of DSNs.

---

## 5. Out-of-office autoreplies

**Real phrasings (template families).**
- "Thank you for your email. I am currently out of the office and will not be able to respond until [Return Date]. For urgent matters, please contact [Alternative Contact] at [Contact Information]." (https://www.examples.com/english/out-of-office-message.html)
- "I am currently out of the office and will be returning on [End Date]. I will have limited access to email during this time. For urgent matters, please contact [Colleague] … Otherwise, I will respond to your message upon my return." (https://growth-grid.ai/blog/out-of-office-message-20-professional-examples-templates/)
- "I am out of the office from (start date) to (return date)." (external variant — https://early-bird.msudenver.edu/how-to-craft-an-effective-out-of-office-message/)
- "Thank you for your message. I am currently out of the office, with no email access. I will be returning on (Date). If you need immediate assistance before then, you may reach me at my mobile – (number)." (https://www.linkedin.com/pulse/seven-examples-professional-out-office-autoresponder-email-ramadoss)

**Brevity norm:** 2–4 sentences; return date + access level + alternate contact is the complete information set. Long OOOs read as odd — cap fictional ones at ~50 words.

**Subject conventions.** Client prefixes the original subject: "Out of Office: {original subject}" (most common); "Auto: {original subject}" (older Outlook convention); French-locale Outlook: "Réponse automatique : {objet}". Some OOO arrive with no subject change at all.

**When/how Auto-Submitted appears.** RFC 3834 recommends all automatic responses carry `Auto-Submitted: auto-replied` (never `auto-generated`, which "MUST NOT be used on a message issued in direct response to another message") — https://datatracker.ietf.org/doc/html/draft-moore-auto-email-response-05, https://www.mailertogo.com/rfc/3834. Common companion headers: `Precedence: auto_reply`/`bulk`, `X-Auto-Response-Suppress: All` (https://www.arp242.net/autoreply.html). Responders suppress: loops (respond to auto-replies), sender's own suppression header, and repeat recipients (typically one reply per sender per absence window).

**Scenario hooks.** Studio producer's OOO replies to a client thread mid-week (French, "Je suis absente du bureau et serai de retour le…"), with the studio coordinator as urgent-contact. Test: extractor must not treat the OOO as the human's actual answer.

---

## 6. Mailing list posts by humans (vs newsletters)

**What list software adds around a human post (Mailman):**
- Subject tag: `[listname] ` prefix on first post, `Re: [listname] ` in-thread (configurable `subject_prefix`).
- Appended footer (`msg_footer`), classic shape (from a real python.org list, anonymized — https://mail.python.org/pipermail/mailman-users/2011-September/072221.html):
  ```
  {Listname} mailing list
  {Listname} at {domain}
  https://{domain}/listinfo/{listname}
  {Listname} FAQ: https://wiki.list.org/…
  Security Policy: https://wiki.list.org/…
  Searchable Archives: https://www.mail-archive.com/…
  Unsubscribe: https://{domain}/options/{listname}/{user}@example.com
  ```
- RFC 2369 List-* headers (List-Help, List-Unsubscribe, List-Post, List-Subscribe, List-Archive — https://datatracker.ietf.org/doc/html/rfc2369) and RFC 2919 `List-Id: {listname} <{listname}.{domain}>` (Mailman adds these: https://docs.mailman3.org/projects/mailman/en/latest/src/mailman/handlers/docs/rfc-2369.html). Announcement-only lists set `List-Post: NO` (real header value).
- Reply-to munging: many lists force `Reply-To:` the list address; etiquette purists argue against it — either way replies land on-list unless hand-edited.
- Digest mode: bundled posts with a table-of-contents, delivered as one mail.

**How the human post differs from a newsletter:**
- Written in the human's own voice, arbitrary length, top-posted or inline-quoting with `>` attribution lines ("On Tue, Sep 8, 2026 at 09:14, X wrote:").
- Signature block delimited by `-- ` (dash-dash-space) with name, affiliation, sometimes a pithy quote.
- No marketing CTA, no tracking pixel language, no "unsubscribe from this newsletter" (the list footer is the unsubscribe).
- Irregular cadence; thread subjects drift; cross-posted announcements repeat across lists with different tags.

**Scenario hooks.** A local "design-mtl" community list: one thread with 3 human posts (each with `[design-mtl]` tag + identical software footer), plus one digest bundle. Extraction signal: same sender, different message shapes; footer is boilerplate, not body content.

---

## 7. Newsletters (independent / small-publisher style)

**Calibration numbers.**
- ~20 lines / ~200 words had the highest click-through in one study (https://www.omnisend.com/blog/email-newsletter-length/); "200 words per newsletter" is a commonly cited recommendation (https://www.wyliecomm.com/email-newsletter-length/).
- 50–125 words is the Boomerang sweet spot for eliciting *responses* (https://emailanalytics.com/ideal-email-length/); deeper monthly updates run 400–600 words (https://www.automateed.com/how-long-should-newsletters-be).
- Average *marketing* email runs 434.48 words with subjects averaging 43.85 characters (AWeber expert analysis via https://www.zippia.com/advice/how-many-emails-are-sent-per-day/); newsletters are read ~51 seconds on average (https://www.adnetis.com/en/length-newsletter/).

**Small-studio weekly structure (recurring skeleton):**
1. Subject: either "Issue #47: {one clear hook}" (issue-number style) or plain hook with no number; 30–50 chars.
2. From: personal — "Maya at Anyfield Studio" (not info@).
3. Intro note, personal voice, 1–3 sentences ("Big week here — we moved offices and shipped the Rive brand system…").
4. One big thing: single main piece, 100–300 words or link-out with a 2-sentence teaser.
5. Links section: 3–6 bullets under "Worth your time" / "Reading list".
6. Small personal/work update paragraph.
7. Signoff: first name only.
8. P.S. line — near-universal indie device for the extra ask ("P.S. We have one client slot opening in October — just reply.").
9. Footer: "You're getting this because you signed up at {site}. Unsubscribe / update preferences." + physical address.

**P.S. conventions.** Sits after the signature, carries the secondary CTA, often references a reply-prompt ("Just hit reply — I read everything").

**Scenario hooks.** The studio's own newsletter "Field Notes" (issue-numbered subjects, personal From, P.S. with the client-slot ask) + one indie newsletter the protagonist subscribes to (different voice: no issue number, longer essay ~400 words). Extraction targets: issue number, the ask, cadence.

---

## 8. French business email conventions

**Formules d'appel (greeting hierarchy — Projet Voltaire, https://www.projet-voltaire.fr/ressources/formule-de-politesse-dans-un-e-mail/):**
- Collègue connu: « Bonjour + prénom » (« Bonjour Pierre »); dropping Bonjour for just the prénom exists but is discouraged; « J'espère que tu vas bien » warms it up.
- Supérieur/client: « Bonjour Madame / Bonjour Monsieur », « Madame, Monsieur », or title form « Madame la Directrice », « Monsieur le Directeur général ». « Chère Madame / Cher Monsieur » only if already acquainted.
- Candidature/démarche: objet « À l'attention de Madame/Monsieur X »; ouverture « Madame, Monsieur ».

**Sign-offs hierarchy (same source):**
- Collègue: « Bien à toi » / « Bien à vous », « Cordialement », « Bien cordialement », « Bonne journée », « Excellente fin de semaine », « Amitiés ».
- Client/supérieur: « Je vous prie d'agréer mes meilleures salutations », « Veuillez recevoir mes salutations distinguées » (with interlocutor title interpolated).
- Attente de réponse: « Dans l'attente de votre réponse, je vous prie d'agréer l'expression de ma considération ».
- Punctuation: « Cordialement » is followed by a comma; avoid abbreviations like « cdt » (explicitly flagged as lazy).
- « Merci d'avance » is everywhere despite being occasionally resented (calques risk).

**Québec vs Paris.**
- Vocabulary (OQLF, decades-standardized): « courriel » (OQLF 1997; France's Commission followed in 2003), « clavardage » (chat), « pourriel » (spam), « hameçonnage » (phishing) — https://lactualite.com/societe/langue-francaise-ils-sont-geniaux-ces-quebecois/, https://www.ledroit.com/actualites/2026/03/07/qui-a-invente-le-mot-courriel-la-petite-histoire-dun-grand-succes-de-la-langue-quebecoise-W6HA4XYJPJDLXISBWNTKHTLTLM/. Note: France never rallied to « clavardage ».
- Tu/vous: Montréal creative studios lean tutoiement early (colleagues, quickly with clients); Paris defaults to vous until explicitly offered the tu. A Montréal–Paris correspondence realistically shows asymmetry: Parisian client writing « vous », Montréal designer replying « tu » by habit.
- Subject prefixes — the reality check: French Outlook uses **RE:** (Réponse) and **TR:** (Transfert); in Canada, RE. « SV: » is *Scandinavian* (SV = Svar in Danish/Norwegian/Swedish/Scelandic), **not** French — a great trap to avoid in the world file (https://en.wikipedia.org/wiki/List_of_email_subject_abbreviations).

**Scenario hooks.** Studio in Montréal: internal French mails are tutoiement + « Bonjour X » … « Merci ! / Bonne journée »; the Paris institutional client uses vous + full ceremony sign-offs. Québécois vocabulary (« courriel », « clavardage ») in internal mail only.

---

## 9. Calendar / invite email conventions

**Google Calendar (documented behaviors).**
- Emails fire on create, update, delete ("If you don't use Calendar, you get emails when someone creates, updates, or deletes an event you're invited to" — https://support.google.com/calendar/answer/37242). Event lands on calendar only after email response for some setups (https://support.google.com/calendar/answer/13159188).
- Subject formats: `Invitation: {event title} @ {calendar-id or google.com}`; updates: "Updated Invitation: [Event Name] @ [Event Date]" (verbatim pattern, https://www.reddit.com/r/ExecutiveAssistants/comments/160587y/); cancellations carry a "Canceled" / "Cancellation" marker.
- Gmail's own filter guidance treats "Invitation from Google Calendar" as the family marker string (https://webapps.stackexchange.com/questions/60188/create-a-gmail-filter-for-calendar-notifications).
- Cross-provider sync mail comes from `noreply-calendar-sync@google.com` (https://support.google.com/calendar/answer/15077640).

**Body skeleton (the email *around* the .ics):**
```
When: Thu Sep 10, 2026 10:00 – 10:30am (America/Toronto)
Where: Meet — meet.google.com/xxx-xxxx-xxx
Who: organizer@studio.example, client@agency.example (3)
Calendar: client@agency.example
Description/Attachments: …
[Going? Yes] [No] [Maybe] [More options]
```
- MIME: `text/calendar; method=REQUEST` (or CANCEL / REPLY) alongside the human-readable part; METHOD drives the updated/canceled variants.
- Responses (from invitees) arrive with subjects like `Accepted: {event title}`, `Declined: …`, `Tentative: …`.

**Scenario hooks.** Client sends an invite: "Invitation: Rive brand review @ agency.example" with When/Where/Who block + .ics; later an "Updated invitation" when the time shifts (extraction: the *new* time vs old), and an "Accepted:" reply loop. Recurring events say "Occurs every Thursday".

---

## 10. Human email style calibration (numbers with sources)

**Length.**
- Boomerang, 40M messages (2016): 50–125 words ⇒ response rates above 50%; 75–100 words peaked at ~51%; both shorter (<25 words) and longer (>125, falling off a cliff by ~2000) do worse — https://blog.boomerangapp.com/2016/02/7-tips-for-getting-more-responses-to-your-emails-with-data/, corroborated at https://blog.hubspot.com/sales/ideal-length-sales-email and https://emailanalytics.com/ideal-email-length/.
- Hunter.io, 34M cold emails: 20–39 words got the highest reply rate (https://hunter.io/blog/cold-email-word-count/) — outbound is even shorter than internal.
- Average *marketing* email: 434.48 words; subject lines average 43.85 characters (AWeber via Zippia — https://www.zippia.com/advice/how-many-emails-are-sent-per-day/).

**Greetings.**
- Usage (survey, multiple-choice so >100%): "Hi {name}" 67%, "Good morning/afternoon/evening" 54%, "Hello" 48%, "Dear" 19%, "Hey" 15% — Preply, https://preply.com/en/blog/email-greetings-and-signoffs/.
- Response rates (~300K messages, Quartz/B. Greenley analysis): "Hey" ≈64% reply rate, "Hello"/"Hi" ≈62–63%, "Dear" ≈57% — via https://www.inc.com/jeff-haden/a-study-of-300000-messages-reveals-best-way-to-start-an-email.html and https://explore.careerbeacon.com/study-finds-which-email-openings-get-the-best-response-rate-i-m-shocked-by-the-results (that source lists Hey 34.8% / Hello 33.9% / Hi 32.1% / Dear 20.6% raw reply rates — numbers differ by cohort; the *ordering* Hey ≥ Hello > Hi > Dear is consistent).

**Sign-offs.**
- Boomerang, 350K threads: "Thanks in advance" 65.7% response, "Thanks" 63.0%, "Thank you" 57.9%, "Regards" 53.5%, "Best regards" 52.9%, "Best" 51.2%, no sign-off at all ~43%; gratitude closings beat baseline by ~36% relatively — https://blog.boomerangapp.com/2017/01/how-to-end-an-email-email-sign-offs/ (mirrored at https://overloop.com/blog/how-to-end-an-email, https://lagrowthmachine.com/email-sign-offs-get-responses/).
- Most-used (not response): "Thank you" 38%, "Thanks" 30% (Preply, above).
- Takeaway for the world file: professional human mails skew short (50–125 words), "Hi {name}" greeting, gratitude-family sign-off; a mail with *no* sign-off exists and is the cold/terse persona marker.

**Reply-quote depth.** No solid published number found (looked for reply-chain depth / quoting conventions studies; only practitioner guidance). Treat as uncalibrated — use project-local judgment: internal threads at a small studio typically carry 1–3 nested quotes before someone starts a fresh thread or trims.

---

## 11. Typo / natural-error patterns in human email

**Taxonomy (the four canonical classes, from typing research + the noisy-channel spell-correction model — Jurafsky SLP3 slides define the exact confusion-matrix operations del/ins/sub/trans: https://web.stanford.edu/~jurafsky/slp3/slides/6_Spell.pdf):**
1. **Transposition** (adjacent swap): teh, adn, taht, thier, recieve — fingers execute the motor plan out of order; "teh" dominates other transpositions of "the" (hte, eth) because of cross-hand anticipatory movement on QWERTY (https://grokipedia.com/page/Teh).
2. **Substitution** (adjacent-key hit): "fpr" for "for", "msil" for "mail" — the Norvig-style corrector weights keyboard proximity (https://www.terseai.org/norvig-spelling).
3. **Omission** (usually of a doubled letter): "tomorow", "acommodate", "beleive".
4. **Insertion/doubling**: "tomorroww", "ann".
- Single-error dominance: ~80% of misspellings contain exactly one error instance (shown for typed text in https://www.irjet.net/archives/V3/i7/IRJET-V3I7503.pdf; consistent with the NLP misspellings survey, https://arxiv.org/html/2501.16836v1).

**Human-email-specific errors (beyond word-level misspelling):**
- Missing capital at sentence start; lowercase "i" mid-sentence; double space after a period (touch-typist habit, reads as over-40 in some circles).
- Autocorrect artifacts: real-word swaps ("ducking"), proper-name mangling ("Hey ANNA" after "Anne").
- Homophone slips: their/there, your/you're — invisible to spellcheck, common when typing fast (real-word/"atomic" errors, https://grokipedia.com/page/Typographical_error).
- Phone-typed correlation: shorter lines, more transpositions/substitutions, dropped final letters ("Thanls!"), sign-off typos cluster in late-day mails. (No formal study located tying device to error rate — treat the *correlation* as plausible-fiction license, the *error classes* as cited.)

**Scenario hooks.** Persona-level dial: the junior designer's mails carry 0–1 typo per short mail (transposition or lowercase start); the principal's are clean; SMS-style one-liners from the ops lead ("thanls — on it") mark phone-typed mails. Keep typos single-error and human-plausible; never let the generator produce word-salad.

---

## 12. Spam / phishing content patterns (structure only)

**Linguistic tells (aggregate awareness-industry sources — https://www.securitymetrics.com/blog/7-ways-recognize-phishing-email, https://usecure.io/blog/the-most-common-examples-of-a-phishing-email, https://security.berkeley.edu/education-awareness/phishing/phishing-examples-archive):**
- Out-of-register politeness: "kindly", "esteemed", "please be advised" where they don't belong; stiff Greeting → Context/Problem → Call to Action → Polite Closing template; over-explanation of simple asks.
- ALL-CAPS segments and stray symbols: "KINDLY EMAIL BACK WITH YOUR PERSONAL EMAIL ADDRESS IF INTERESTED IN THIS JOB POSITION" (Berkeley archive specimen shape); "Inc®".
- Urgency framing: 24–48h deadlines ("Your account will be deactivated unless you verify within 48 hours"); fear + confusion stacking ("suspicious activity on your account — secure it now").

**Template shapes to generate:**
1. **Fake invoice / invoice-zip**: attachment named `invoice_{5-digit}.zip` or "INVOICE_0926.pdf.zip"; 2–3 lines: "Please find attached invoice for services. Kindly confirm receipt and process payment." Targets finance/ops.
2. **Gift-card BEC**: very short, no links; "Are you available? I'm in a meeting all day and need a quick favor." → second turn: buy Apple/iTunes gift cards, "scratch the back and send me the codes"; display name = the principal's name, reply-to = freemail address. (Structure documented across awareness archives; no victim data used.)
3. **Account upgrade/expire**: "Your mailbox storage is full / account expires in 48 hours — validate to avoid deactivation"; button "KEEP MY ACCOUNT".
4. **Unusual activity**: "We detected a suspicious sign-in from a new device. If this wasn't you, secure your account." + credential link.
5. **HR/policy lure**: "Important: 2026 benefits policy update" with malicious attachment; exploits trusted internal sender name.
6. **Advance-fee**: foreign-official narrative, large trapped sum, "strictly confidential", bank-details ask.
7. **Refund/tax rebate**: "You are owed a council-tax / tax refund; provide bank details to receive it."
8. **File-share lure**: "Document too large to send — click to view" on a Dropbox/Docs lookalike; real platform logos + "legitimate-looking fine print" (usecure).

**Display-name spoof patterns.** IT-helpdesk or CEO display name over a freemail/local-part address ("IT Helpdesk" <helpdesk.support.2026@freemail.example>); lookalike domains (studıo with dotless i, `-support` suffixed domain). AI-era phish specifically *lacks* the old grammar errors — clean prose is no longer a signal (usecure).

**Scenario hooks.** Two synthetic phish hit the studio inbox: the gift-card BEC (display-name = the principal, two-turn exchange) and an invoice-zip to the ops lead. The world file keeps structure + tells only; all senders/domains fictional freemail lookalikes.

---

## Sources

- https://clerk.com/blog/how-we-roll-email-verification
- https://www.maestrolabs.com/email-templates/3-powerful-otp-email-templates-examples
- https://learn.microsoft.com/en-us/answers/questions/4666987/im-getting-a-lot-of-unrequested-verification-codes
- https://smartsmssolutions.com/resources/blog/sms-templates/business-message-templates/how-to-create-effective-otp-messages-templates-best-practices
- https://randomnr.com/otp-code-generator/ · https://elysiatools.com/en/tools/otp-generator
- https://www.socketlabs.com/blog/effective-transactional-email-design-the-anatomy-of-a-receipt-email/
- https://mailchimp.com/resources/shipping-confirmation-emails/ · https://www.mailersend.com/blog/shipping-emails · https://www.sequenzy.com/blog/shipping-notification-email-templates
- https://docs.stripe.com/receipts · https://docs.stripe.com/terminal/features/receipts · https://stripe.com/en-NL/blog/email-receipts
- https://docs.github.com/en/subscriptions-and-notifications/reference/email-notification-headers
- https://docs.github.com/en/account-and-profile/managing-subscriptions-and-notifications-on-github/setting-up-notifications/configuring-notifications
- https://github.com/orgs/community/discussions/146228 · https://github.com/orgs/community/discussions/71908
- https://www.squidly.ink/articles/slack-email-notifications-master-optimize-troubleshoot · https://frontdeskchat.com/books/slack/access-your-account/update-email-subscription-slack/
- https://help.figma.com/hc/en-us/articles/360039813234-Manage-your-notification-preferences · https://support.tettra.com/account-management/daily-and-weekly-digest-email
- https://www.rfc-editor.org/rfc/rfc3464.txt
- https://www.postfix.org/bounce.5.html · https://manpages.ubuntu.com/manpages/trusty/man5/bounce.5.html
- https://www.examples.com/english/out-of-office-message.html · https://growth-grid.ai/blog/out-of-office-message-20-professional-examples-templates/ · https://early-bird.msudenver.edu/how-to-craft-an-effective-out-of-office-message/
- https://datatracker.ietf.org/doc/html/draft-moore-auto-email-response-05 · https://www.mailertogo.com/rfc/3834 · https://www.arp242.net/autoreply.html
- https://mail.python.org/pipermail/mailman-users/2011-September/072221.html
- https://docs.mailman3.org/projects/mailman/en/latest/src/mailman/handlers/docs/rfc-2369.html · https://datatracker.ietf.org/doc/html/rfc2369
- https://www.omnisend.com/blog/email-newsletter-length/ · https://www.wyliecomm.com/email-newsletter-length/ · https://emailanalytics.com/ideal-email-length/ · https://www.automateed.com/how-long-should-newsletters-be · https://www.adnetis.com/en/length-newsletter/
- https://www.zippia.com/advice/how-many-emails-are-sent-per-day/ (AWeber 434.48-word / 43.85-char figures)
- https://www.projet-voltaire.fr/ressources/formule-de-politesse-dans-un-e-mail/
- https://lactualite.com/societe/langue-francaise-ils-sont-geniaux-ces-quebecois/ · https://www.ledroit.com/actualites/2026/03/07/qui-a-invente-le-mot-courriel-la-petite-histoire-dun-grand-succes-de-la-langue-quebecoise-W6HA4XYJPJDLXISBWNTKHTLTLM/
- https://en.wikipedia.org/wiki/List_of_email_subject_abbreviations
- https://support.google.com/calendar/answer/37242 · https://support.google.com/calendar/answer/13159188 · https://support.google.com/calendar/answer/15077640
- https://www.reddit.com/r/ExecutiveAssistants/comments/160587y/ · https://webapps.stackexchange.com/questions/60188/create-a-gmail-filter-for-calendar-notifications
- https://blog.boomerangapp.com/2016/02/7-tips-for-getting-more-responses-to-your-emails-with-data/ (40M-message length study)
- https://blog.boomerangapp.com/2017/01/how-to-end-an-email-email-sign-offs/ (350K-thread sign-off study) · https://overloop.com/blog/how-to-end-an-email · https://lagrowthmachine.com/email-sign-offs-get-responses/
- https://preply.com/en/blog/email-greetings-and-signoffs/ · https://gusto.com/resources/articles/business-growth/reply-work-emails
- https://www.inc.com/jeff-haden/a-study-of-300000-messages-reveals-best-way-to-start-an-email.html · https://explore.careerbeacon.com/study-finds-which-email-openings-get-the-best-response-rate-i-m-shocked-by-the-results
- https://hunter.io/blog/cold-email-word-count/
- https://web.stanford.edu/~jurafsky/slp3/slides/6_Spell.pdf · https://www.terseai.org/norvig-spelling · https://arxiv.org/html/2501.16836v1 · https://www.irjet.net/archives/V3/i7/IRJET-V3I7503.pdf · https://grokipedia.com/page/Teh · https://grokipedia.com/page/Typographical_error
- https://www.securitymetrics.com/blog/7-ways-recognize-phishing-email · https://usecure.io/blog/the-most-common-examples-of-a-phishing-email · https://security.berkeley.edu/education-awareness/phishing/phishing-examples-archive

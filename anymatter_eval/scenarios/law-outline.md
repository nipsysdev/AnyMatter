# Validation scenario outline — Roy & Okonkwo Immigration Law (for expand tool validation)

Small two-partner immigration law practice in Montréal. The eval inbox
belongs to partner **Adaeze Okonkwo**. Span: **March 2025 → August 2026**.
Target corpus: **~40 emails**. Languages: English + French (clients).

## Cast

- **Practice (3):** Adaeze Okonkwo (partner; aliases "A. Okonkwo",
  "Ada"), Julien Roy (partner, French-first), Martine Côté
  (paralegal — writes formal French to clients).
- **Clients:** Famille Kobayashi (work-permit renewal, English),
  **Marie Tremblay** #1 (spousal sponsorship, French, *tu*),
  Claire Nkemelu (refugee hearing, formal).
- **Collision pair:** **Marie Tremblay** #1 (client, above) and
  **Marie Tremblay** #2, a notary at a downtown firm — identical display
  name, different people. They exchange notarized documents, so both
  appear in the inbox.
- **Vendors/services:** Desjardins-adjacent bank "Banque Nord"
  (trust-account receipts from notifications@), the CIC/IRCC-style
  portal "PortailDroit" (OTP codes, filing notifications), practice
  management SaaS "DossierPro" (invoices), printer for hearing binders.
- **Newsletter:** "Droit MTL" weekly (French, list headers).
- **Mailing list:** the Montréal bar's practice list (humans post).
- **Traps:** the Droit MTL editor byline; an expert witness quoted in a
  forwarded judgment.
- **Spam:** one legal-services directory phish.

## Matters

1. **Kobayashi work-permit renewal** — chain of 4 (deadline value table
   changes once mid-chain when the portal backlog shifts).
2. **Tremblay sponsorship** — French *tu* thread + one calendar invite;
   subject collides with the Kobayashi thread ("RE: Dossier").
3. **Trust-account ops** — bank receipts (one carries a marketing
   footer via ESP), DossierPro invoices.

## Stress cases (all seven required)

Bank receipt with marketing footer (transactional truth, newsletter
headers); same notifications@ address delivering a receipt, a filing
mention, and a weekly digest; Julien's OOO autoreply (human sender,
automated class, French); a human post to the bar list; a DSN bounce
wrapping a Droit MTL issue; the two Marie Tremblays; the sponsorship
*tu* thread counts as the French thread.

## Calibration targets (wide — validation scenario)

automated share 0.30–0.50 · top-10 senders 0.20–0.50 · one-appearance
senders 0.30–0.50 · singleton conversations 0.85–0.97 · span ≥ 12
months · ≥ 1 French thread · floors: personal ≥ 8, newsletter ≥ 3,
transactional ≥ 5, notification ≥ 4, calendar ≥ 2, automated ≥ 3.

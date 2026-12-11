## Summary

- What changed:
- Why:

## Validation

- [ ] `cargo xtask ci` (fmt check, clippy, unit tests, rustdoc fences, doc tests)
- [ ] `cargo xtask onramp all` and `cargo xtask folio all` if docs changed

## Governance Checklist

- [ ] Public API impact assessed against semver policy (`docs/governance/api-stability-policy.md`)
- [ ] Feature-flag behavior/contract updated if applicable
- [ ] Changelog/docs updated for user-visible behavior changes

## Operations Checklist

- [ ] Relevant runbook(s) updated or confirmed:
  - [ ] `docs/runbooks/auth-credential-rotation.md`
  - [ ] `docs/runbooks/rate-limit-incident.md`
  - [ ] `docs/runbooks/retry-tuning.md`
  - [ ] `docs/runbooks/salesforce-api-version-upgrade.md`

## Live Contract Coverage (when applicable)

- [ ] Live tests considered/updated: `crates/force/tests/live_salesforce.rs` and `crates/force-pubsub/tests/live_salesforce_pubsub.rs`
- [ ] Nightly workflow compatibility confirmed: `.github/workflows/live-contract.yml`
- [ ] If intentionally skipped, reason documented below

## Notes

- Risk / rollout notes:
- Follow-ups:


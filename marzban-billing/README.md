# marzlite-billing

Reseller billing report on Marzban's own tables.

## Wire-up
Copy this crate next to `panel/`, then `patch -p1 < integration/marzlite-billing.patch`
from the repo root. It adds `panel/src/billing.rs` and one-line hooks in
Cargo.toml, main.rs, config.rs, users.rs (delete) and api.rs (router).
Every delete path goes through `users::delete`, so all of them are covered.

## Setting
`BILL_CURRENT_USAGE_ON_DELETE` in `.env`, default off (same as live). When on,
deleting a user also writes their current usage to `user_deletions.used_traffic`.
Earlier resets are still written only by the existing DB trigger.

## API (Bearer token)
- `GET /api/billing` : sudo sees every admin; a reseller sees only themselves. Totals only.
- `GET /api/billing/{admin}` : totals plus one line per user (live and deleted).
- Add `?format=csv`. The first gives one total row per admin (also for CSV);
  the second includes the user rows.

## Reading the numbers (bytes)
- `counter`: what usage recording added to the admin, including users later
  deleted or reset. Bill a period as the difference between two reports.
- `itemised`: per-user breakdown. It can differ from `counter`: with the setting
  off, deleted users' current usage is missing from it, and changing a user's
  owner moves their itemised usage but not the counter.
- No period filter: after a deletion the trigger's rows are dated at deletion,
  not at the original reset, so date ranges would bill some usage twice.
- Deleted users and deleted admins only have an id number; Marzban keeps no name.

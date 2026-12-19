-- A single payment may be reconciled against at most one settlement line.
-- This prevents duplicate allocations even when manual/reprocess requests race.
create unique index if not exists settlement_items_one_matched_payment_idx
    on settlement_items (organization_id, payment_id)
    where payment_id is not null and match_status = 'matched';

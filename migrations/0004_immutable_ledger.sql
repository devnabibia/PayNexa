-- Financial ledger records are immutable after insertion.
-- Corrections must be represented by compensating journal transactions.
create or replace function paynexa_reject_ledger_mutation()
returns trigger
language plpgsql
as $$
begin
    raise exception 'ledger records are immutable; use a compensating transaction'
        using errcode = '55000';
end;
$$;

drop trigger if exists ledger_transactions_immutable on ledger_transactions;
create trigger ledger_transactions_immutable
before update or delete on ledger_transactions
for each row execute function paynexa_reject_ledger_mutation();

drop trigger if exists ledger_entries_immutable on ledger_entries;
create trigger ledger_entries_immutable
before update or delete on ledger_entries
for each row execute function paynexa_reject_ledger_mutation();

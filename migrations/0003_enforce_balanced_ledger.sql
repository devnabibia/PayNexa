-- Enforce balanced double-entry journal transactions at commit time.
-- The constraint triggers are deferred so callers can insert the journal header
-- and all debit/credit lines in one database transaction.

create or replace function paynexa_assert_ledger_transaction_balanced()
returns trigger
language plpgsql
as $$
declare
    target_transaction uuid;
    entry_count bigint;
begin
    if tg_table_name = 'ledger_transactions' then
        target_transaction := new.id;
    elsif tg_op = 'UPDATE' and old.transaction_id <> new.transaction_id then
        raise exception 'ledger entry transaction_id cannot be changed';
    elsif tg_op = 'DELETE' then
        target_transaction := old.transaction_id;
    else
        target_transaction := new.transaction_id;
    end if;

    select count(*) into entry_count
    from ledger_entries
    where transaction_id = target_transaction;

    if entry_count = 0 then
        raise exception 'ledger transaction % must contain entries', target_transaction
            using errcode = '23514';
    end if;

    if exists (
        select 1
        from ledger_entries
        where transaction_id = target_transaction
        group by currency
        having sum(case when direction = 'debit' then amount_minor else 0 end)
            <> sum(case when direction = 'credit' then amount_minor else 0 end)
    ) then
        raise exception 'ledger transaction % is not balanced per currency', target_transaction
            using errcode = '23514';
    end if;

    return null;
end;
$$;

drop trigger if exists ledger_transaction_balance_check on ledger_transactions;
create constraint trigger ledger_transaction_balance_check
after insert or update on ledger_transactions
deferrable initially deferred
for each row execute function paynexa_assert_ledger_transaction_balanced();

drop trigger if exists ledger_entry_balance_check on ledger_entries;
create constraint trigger ledger_entry_balance_check
after insert or update or delete on ledger_entries
deferrable initially deferred
for each row execute function paynexa_assert_ledger_transaction_balanced();

-- Double-entry journal for successful payment captures.
-- Amounts are stored in integer minor units (KES cents in v1).
create table ledger_accounts (
    id uuid primary key default gen_random_uuid(),
    org text not null,
    code text not null,
    name text not null,
    account_type text not null check (account_type in ('asset', 'liability', 'equity', 'income', 'expense')),
    currency char(3) not null default 'KES',
    created_at timestamptz not null default now(),
    unique (org, code, currency)
);

create table ledger_transactions (
    id uuid primary key default gen_random_uuid(),
    org text not null,
    source_type text not null,
    source_id text not null,
    currency char(3) not null,
    amount_minor bigint not null check (amount_minor > 0),
    description text not null,
    created_at timestamptz not null default now(),
    unique (org, source_type, source_id)
);

create table ledger_entries (
    id bigserial primary key,
    transaction_id uuid not null references ledger_transactions(id) on delete restrict,
    account_id uuid not null references ledger_accounts(id) on delete restrict,
    debit_minor bigint not null default 0 check (debit_minor >= 0),
    credit_minor bigint not null default 0 check (credit_minor >= 0),
    created_at timestamptz not null default now(),
    check ((debit_minor > 0 and credit_minor = 0) or (credit_minor > 0 and debit_minor = 0))
);

create index ledger_transactions_org_created on ledger_transactions (org, created_at desc);
create index ledger_entries_transaction on ledger_entries (transaction_id);
create index ledger_entries_account on ledger_entries (account_id);

-- Every posted journal must balance before its transaction can commit.
create function assert_ledger_transaction_balanced() returns trigger
language plpgsql as $$
declare
    journal_id uuid;
    debit_total bigint;
    credit_total bigint;
    entry_count bigint;
begin
    journal_id := coalesce(new.transaction_id, old.transaction_id);
    select coalesce(sum(debit_minor), 0),
           coalesce(sum(credit_minor), 0),
           count(*)
      into debit_total, credit_total, entry_count
      from ledger_entries
     where transaction_id = journal_id;

    if entry_count < 2 or debit_total <> credit_total then
        raise exception 'ledger transaction % is not balanced', journal_id;
    end if;
    return null;
end;
$$;

create constraint trigger ledger_entries_must_balance
after insert or update or delete on ledger_entries
deferrable initially deferred
for each row execute function assert_ledger_transaction_balanced();

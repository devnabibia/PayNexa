use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

type UnknownOutcomeRow = (String, Option<String>, Option<i64>, Option<String>);

async fn setup() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect to PostgreSQL test database");
    sqlx::migrate!()
        .run(&pool)
        .await
        .expect("apply PayNexa migrations");
    Some(pool)
}

async fn create_org(pool: &PgPool) -> String {
    let id = format!("ledger_test_{}", Uuid::new_v4().simple());
    sqlx::query("insert into organizations (id, name) values ($1, 'Ledger integration test')")
        .bind(&id)
        .execute(pool)
        .await
        .expect("create test organization");
    id
}

#[tokio::test]
async fn postgres_enforces_nonempty_balanced_ledger_per_currency() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL is not configured; skipping PostgreSQL integration test");
        return;
    };
    let org = create_org(&pool).await;

    // A journal with no entries must not commit.
    let empty_id = Uuid::new_v4();
    let mut empty = pool.begin().await.unwrap();
    sqlx::query("insert into ledger_transactions (id, organization_id, description) values ($1, $2, 'empty journal')")
        .bind(empty_id)
        .bind(&org)
        .execute(&mut *empty)
        .await
        .unwrap();
    assert!(
        empty.commit().await.is_err(),
        "empty journal unexpectedly committed"
    );

    // Debit and credit totals must balance independently for each currency.
    let unbalanced_id = Uuid::new_v4();
    let mut unbalanced = pool.begin().await.unwrap();
    sqlx::query("insert into ledger_transactions (id, organization_id, description) values ($1, $2, 'unbalanced journal')")
        .bind(unbalanced_id)
        .bind(&org)
        .execute(&mut *unbalanced)
        .await
        .unwrap();
    for (direction, amount) in [("debit", 100_i64), ("credit", 90_i64)] {
        sqlx::query("insert into ledger_entries (id, transaction_id, organization_id, account_code, direction, amount_minor, currency) values ($1, $2, $3, 'test_account', $4, $5, 'KES')")
            .bind(Uuid::new_v4())
            .bind(unbalanced_id)
            .bind(&org)
            .bind(direction)
            .bind(amount)
            .execute(&mut *unbalanced)
            .await
            .unwrap();
    }
    assert!(
        unbalanced.commit().await.is_err(),
        "unbalanced journal unexpectedly committed"
    );

    // A balanced multi-currency journal should commit successfully.
    let balanced_id = Uuid::new_v4();
    let mut balanced = pool.begin().await.unwrap();
    sqlx::query("insert into ledger_transactions (id, organization_id, description) values ($1, $2, 'balanced journal')")
        .bind(balanced_id)
        .bind(&org)
        .execute(&mut *balanced)
        .await
        .unwrap();
    for (currency, direction, amount) in [
        ("KES", "debit", 250_i64),
        ("KES", "credit", 250_i64),
        ("USD", "debit", 125_i64),
        ("USD", "credit", 125_i64),
    ] {
        sqlx::query("insert into ledger_entries (id, transaction_id, organization_id, account_code, direction, amount_minor, currency) values ($1, $2, $3, 'test_account', $4, $5, $6)")
            .bind(Uuid::new_v4())
            .bind(balanced_id)
            .bind(&org)
            .bind(direction)
            .bind(amount)
            .bind(currency)
            .execute(&mut *balanced)
            .await
            .unwrap();
    }
    balanced
        .commit()
        .await
        .expect("balanced journal should commit");

    // GitHub Actions provisions a fresh disposable PostgreSQL instance per run.
    // Leave successful rows in place so DELETE triggers do not invalidate the
    // ledger invariant during test cleanup.
}


#[tokio::test]
async fn postgres_rejects_mutation_of_committed_ledger_records() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL is not configured; skipping PostgreSQL integration test");
        return;
    };
    let org = create_org(&pool).await;
    let journal_id = Uuid::new_v4();
    let debit_id = Uuid::new_v4();
    let mut tx = pool.begin().await.unwrap();

    sqlx::query("insert into ledger_transactions (id, organization_id, description) values ($1, $2, 'immutable journal')")
        .bind(journal_id)
        .bind(&org)
        .execute(&mut *tx)
        .await
        .unwrap();

    for (id, direction) in [(debit_id, "debit"), (Uuid::new_v4(), "credit")] {
        sqlx::query("insert into ledger_entries (id, transaction_id, organization_id, account_code, direction, amount_minor, currency) values ($1, $2, $3, 'immutable_test', $4, 500, 'KES')")
            .bind(id)
            .bind(journal_id)
            .bind(&org)
            .bind(direction)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.expect("balanced journal should commit");

    let update_entry = sqlx::query("update ledger_entries set amount_minor = 600 where id = $1")
        .bind(debit_id)
        .execute(&pool)
        .await;
    assert!(
        update_entry.is_err(),
        "committed ledger entry unexpectedly allowed an update"
    );

    let delete_entry = sqlx::query("delete from ledger_entries where id = $1")
        .bind(debit_id)
        .execute(&pool)
        .await;
    assert!(
        delete_entry.is_err(),
        "committed ledger entry unexpectedly allowed deletion"
    );

    let update_journal = sqlx::query("update ledger_transactions set description = 'rewritten' where id = $1")
        .bind(journal_id)
        .execute(&pool)
        .await;
    assert!(
        update_journal.is_err(),
        "committed ledger transaction unexpectedly allowed an update"
    );

    let delete_journal = sqlx::query("delete from ledger_transactions where id = $1")
        .bind(journal_id)
        .execute(&pool)
        .await;
    assert!(
        delete_journal.is_err(),
        "committed ledger transaction unexpectedly allowed deletion"
    );
}


#[tokio::test]
async fn postgres_webhook_outbox_is_tenant_scoped_and_deduplicated() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL is not configured; skipping PostgreSQL integration test");
        return;
    };
    let org = create_org(&pool).await;
    let endpoint_id = Uuid::new_v4();
    let event_id = format!("webhook_test_{}", Uuid::new_v4().simple());
    let delivery_id = Uuid::new_v4();

    sqlx::query("insert into webhook_endpoints (id, organization_id, url, secret_ciphertext, description) values ($1, $2, 'https://hooks.example.test/paynexa', $3, 'integration test')")
        .bind(endpoint_id)
        .bind(&org)
        .bind(vec![1_u8, 2, 3, 4])
        .execute(&pool)
        .await
        .expect("create tenant webhook endpoint");

    sqlx::query("insert into webhook_events (id, organization_id, event_type, payload, signature) values ($1, $2, 'payment.succeeded', '{}'::jsonb, 'test-signature')")
        .bind(&event_id)
        .bind(&org)
        .execute(&pool)
        .await
        .expect("create webhook event");

    sqlx::query("insert into webhook_deliveries (id, organization_id, endpoint_id, event_id) values ($1, $2, $3, $4)")
        .bind(delivery_id)
        .bind(&org)
        .bind(endpoint_id)
        .bind(&event_id)
        .execute(&pool)
        .await
        .expect("enqueue webhook delivery");

    let duplicate = sqlx::query("insert into webhook_deliveries (id, organization_id, endpoint_id, event_id) values ($1, $2, $3, $4)")
        .bind(Uuid::new_v4())
        .bind(&org)
        .bind(endpoint_id)
        .bind(&event_id)
        .execute(&pool)
        .await;
    assert!(duplicate.is_err(), "duplicate endpoint/event delivery was accepted");

    let insecure_url = sqlx::query("insert into webhook_endpoints (id, organization_id, url, secret_ciphertext) values ($1, $2, 'http://hooks.example.test/paynexa', $3)")
        .bind(Uuid::new_v4())
        .bind(&org)
        .bind(vec![9_u8])
        .execute(&pool)
        .await;
    assert!(insecure_url.is_err(), "non-HTTPS webhook URL was accepted");

    let other_org = create_org(&pool).await;
    let cross_tenant = sqlx::query("insert into webhook_deliveries (id, organization_id, endpoint_id, event_id) values ($1, $2, $3, $4)")
        .bind(Uuid::new_v4())
        .bind(&other_org)
        .bind(endpoint_id)
        .bind(&event_id)
        .execute(&pool)
        .await;
    assert!(
        cross_tenant.is_err(),
        "cross-tenant webhook endpoint reference was accepted"
    );
}


#[tokio::test]
async fn postgres_webhook_worker_claim_query_uses_skip_locked_queue_semantics() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL is not configured; skipping PostgreSQL integration test");
        return;
    };
    let org = create_org(&pool).await;
    let endpoint_id = Uuid::new_v4();
    let event_id = format!("worker_claim_{}", Uuid::new_v4().simple());
    let delivery_id = Uuid::new_v4();

    sqlx::query("insert into webhook_endpoints (id, organization_id, url, secret_ciphertext) values ($1, $2, 'https://hooks.example.test/worker', $3)")
        .bind(endpoint_id)
        .bind(&org)
        .bind(vec![1_u8, 2, 3, 4])
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query("insert into webhook_events (id, organization_id, event_type, payload, signature) values ($1, $2, 'payment.succeeded', '{}'::jsonb, 'test-signature')")
        .bind(&event_id)
        .bind(&org)
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query("insert into webhook_deliveries (id, organization_id, endpoint_id, event_id) values ($1, $2, $3, $4)")
        .bind(delivery_id)
        .bind(&org)
        .bind(endpoint_id)
        .bind(&event_id)
        .execute(&pool)
        .await
        .unwrap();

    // This is the same lock/limit ordering used by the worker. Keep the first
    // transaction open to prove a second worker skips rather than double-claims.
    let mut first = pool.begin().await.unwrap();
    let claimed: Option<Uuid> = sqlx::query_scalar(
        "select d.id from webhook_deliveries d \
         join webhook_endpoints e on e.id = d.endpoint_id and e.organization_id = d.organization_id \
         join webhook_events ev on ev.id = d.event_id and ev.organization_id = d.organization_id \
         where e.enabled = true and d.status = 'pending' and d.endpoint_id = $1 and d.organization_id = $2 \
         order by d.next_attempt_at, d.created_at limit 10 for update of d skip locked"
    )
    .bind(endpoint_id)
    .bind(&org)
    .fetch_optional(&mut *first)
    .await
    .expect("worker queue claim query should be valid PostgreSQL");
    assert_eq!(claimed, Some(delivery_id));

    let mut second = pool.begin().await.unwrap();
    let skipped: Option<Uuid> = sqlx::query_scalar(
        "select d.id from webhook_deliveries d \
         join webhook_endpoints e on e.id = d.endpoint_id and e.organization_id = d.organization_id \
         join webhook_events ev on ev.id = d.event_id and ev.organization_id = d.organization_id \
         where e.enabled = true and d.status = 'pending' and d.endpoint_id = $1 and d.organization_id = $2 \
         order by d.next_attempt_at, d.created_at limit 10 for update of d skip locked"
    )
    .bind(endpoint_id)
    .bind(&org)
    .fetch_optional(&mut *second)
    .await
    .expect("second worker claim query should be valid PostgreSQL");
    assert_eq!(skipped, None, "a concurrent worker must skip locked deliveries");

    second.rollback().await.unwrap();
    first.rollback().await.unwrap();
}


#[tokio::test]
async fn postgres_api_keys_are_tenant_scoped_and_revocable() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL is not configured; skipping PostgreSQL integration test");
        return;
    };
    let org = create_org(&pool).await;
    let other_org = create_org(&pool).await;
    let key_id = Uuid::new_v4();
    let key_hash = format!("test_key_hash_{}", Uuid::new_v4().simple());
    let key_prefix = "nc_test_ab12cd34";

    sqlx::query("insert into api_keys (id, organization_id, key_hash, key_prefix, label) values ($1, $2, $3, $4, 'integration test')")
        .bind(key_id)
        .bind(&org)
        .bind(&key_hash)
        .bind(key_prefix)
        .execute(&pool)
        .await
        .expect("create test API key");

    let visible_to_owner: bool = sqlx::query_scalar(
        "select exists(select 1 from api_keys where id = $1 and organization_id = $2 and revoked_at is null)"
    )
    .bind(key_id)
    .bind(&org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(visible_to_owner, "owner should see its active key");

    let stored_scopes: Vec<String> = sqlx::query_scalar(
        "select scopes from api_keys where id = $1 and organization_id = $2"
    )
    .bind(key_id)
    .bind(&org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_scopes, vec!["*".to_string()], "legacy/default keys keep full access");

    let restricted_id = Uuid::new_v4();
    let restricted_hash = format!("test_restricted_key_hash_{}", Uuid::new_v4().simple());
    let restricted_scopes = vec!["payments:read".to_string(), "payments:write".to_string()];
    sqlx::query("insert into api_keys (id, organization_id, key_hash, key_prefix, label, scopes) values ($1, $2, $3, 'nc_test_restrict', 'read-only integration', $4)")
        .bind(restricted_id)
        .bind(&org)
        .bind(&restricted_hash)
        .bind(&restricted_scopes)
        .execute(&pool)
        .await
        .expect("create restricted API key");
    let stored_restricted_scopes: Vec<String> = sqlx::query_scalar(
        "select scopes from api_keys where id = $1 and organization_id = $2"
    )
    .bind(restricted_id)
    .bind(&org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_restricted_scopes, restricted_scopes, "restricted scopes should persist exactly");

    let cross_tenant_revoke: Option<String> = sqlx::query_scalar(
        "update api_keys set revoked_at = now() where id = $1 and organization_id = $2 and revoked_at is null returning key_hash"
    )
    .bind(key_id)
    .bind(&other_org)
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert!(cross_tenant_revoke.is_none(), "another tenant must not revoke this key");

    let revoked_hash: Option<String> = sqlx::query_scalar(
        "update api_keys set revoked_at = now() where id = $1 and organization_id = $2 and revoked_at is null returning key_hash"
    )
    .bind(key_id)
    .bind(&org)
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(revoked_hash.as_deref(), Some(key_hash.as_str()));

    let still_active: bool = sqlx::query_scalar(
        "select exists(select 1 from api_keys where id = $1 and organization_id = $2 and revoked_at is null)"
    )
    .bind(key_id)
    .bind(&org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!still_active, "revoked API key must no longer be active");
}


#[tokio::test]
async fn postgres_api_key_rate_limit_is_shared_and_resets_each_minute() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL is not configured; skipping PostgreSQL integration test");
        return;
    };
    let org = create_org(&pool).await;
    let key_hash = format!("rate_limit_test_{}", Uuid::new_v4().simple());

    async fn consume(pool: &PgPool, key_hash: &str, limit: i32) -> bool {
        let count: i32 = sqlx::query_scalar(
            "insert into api_rate_limits (key_hash, window_started_at, request_count) \
             values ($1, date_trunc('minute', now()), 1) \
             on conflict (key_hash) do update set \
               window_started_at = case \
                 when api_rate_limits.window_started_at < date_trunc('minute', now()) \
                 then date_trunc('minute', now()) else api_rate_limits.window_started_at end, \
               request_count = case \
                 when api_rate_limits.window_started_at < date_trunc('minute', now()) \
                 then 1 else api_rate_limits.request_count + 1 end, \
               updated_at = now() \
             returning request_count"
        )
        .bind(key_hash)
        .fetch_one(pool)
        .await
        .unwrap();
        count <= limit
    }

    assert!(consume(&pool, &key_hash, 2).await, "first request should be allowed");
    assert!(consume(&pool, &key_hash, 2).await, "second request should be allowed");
    assert!(!consume(&pool, &key_hash, 2).await, "third request should be throttled");

    sqlx::query("update api_rate_limits set window_started_at = now() - interval '2 minutes' where key_hash = $1")
        .bind(&key_hash)
        .execute(&pool)
        .await
        .unwrap();
    assert!(consume(&pool, &key_hash, 2).await, "request should be allowed after a new minute window");

    let stored_org: String = sqlx::query_scalar("select id from organizations where id = $1")
        .bind(&org)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored_org, org);
}


#[tokio::test]
async fn postgres_idempotency_unknown_outcomes_are_never_reclaimed() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL is not configured; skipping PostgreSQL integration test");
        return;
    };
    let org = create_org(&pool).await;
    let key = format!("payment_{}", Uuid::new_v4().simple());
    let request_hash = format!("request_hash_{}", Uuid::new_v4().simple());

    sqlx::query("insert into idempotency_keys (organization_id, idempotency_key, request_hash, state, payment_reference, amount_minor, currency) values ($1, $2, $3, 'processing', 'ORDER-123', 4200, 'KES')")
        .bind(&org)
        .bind(&key)
        .bind(&request_hash)
        .execute(&pool)
        .await
        .expect("create first payment reservation");

    let duplicate = sqlx::query("insert into idempotency_keys (organization_id, idempotency_key, request_hash, state) values ($1, $2, $3, 'processing') on conflict (organization_id, idempotency_key) do nothing")
        .bind(&org)
        .bind(&key)
        .bind(&request_hash)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(duplicate.rows_affected(), 0, "a duplicate request must not reclaim an existing reservation");

    sqlx::query("update idempotency_keys set created_at = now() - interval '10 minutes' where organization_id = $1 and idempotency_key = $2")
        .bind(&org)
        .bind(&key)
        .execute(&pool)
        .await
        .unwrap();
    let stale_transition = sqlx::query(
        "update idempotency_keys set state = 'unknown' where organization_id = $1 and idempotency_key = $2 and state = 'processing' and response_body is null and created_at < now() - interval '5 minutes'"
    )
    .bind(&org)
    .bind(&key)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(stale_transition.rows_affected(), 1, "stale processing reservation should transition to unknown");

    let retry = sqlx::query("insert into idempotency_keys (organization_id, idempotency_key, request_hash, state) values ($1, $2, $3, 'processing') on conflict (organization_id, idempotency_key) do nothing")
        .bind(&org)
        .bind(&key)
        .bind(&request_hash)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(retry.rows_affected(), 0, "unknown payment outcomes must never be reprocessed automatically");

    let stored_state: String = sqlx::query_scalar(
        "select state from idempotency_keys where organization_id = $1 and idempotency_key = $2"
    )
    .bind(&org)
    .bind(&key)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_state, "unknown");

    let other_org = create_org(&pool).await;
    let other_key = format!("other_payment_{}", Uuid::new_v4().simple());
    sqlx::query("insert into idempotency_keys (organization_id, idempotency_key, request_hash, state) values ($1, $2, 'other_hash', 'unknown')")
        .bind(&other_org)
        .bind(&other_key)
        .execute(&pool)
        .await
        .unwrap();

    let visible_unknowns: Vec<UnknownOutcomeRow> = sqlx::query_as(
        "select idempotency_key, payment_reference, amount_minor, currency from idempotency_keys where organization_id = $1 and state = 'unknown'"
    )
    .bind(&org)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(visible_unknowns.len(), 1, "unknown outcome list must be tenant-scoped");
    assert_eq!(visible_unknowns[0].0, key);
    assert_eq!(visible_unknowns[0].1.as_deref(), Some("ORDER-123"));
    assert_eq!(visible_unknowns[0].2, Some(4200));
    assert_eq!(visible_unknowns[0].3.as_deref(), Some("KES"));
}

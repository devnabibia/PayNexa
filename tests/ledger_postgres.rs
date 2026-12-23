use sqlx::{postgres::PgPoolOptions, Connection, PgConnection};

#[tokio::test]
async fn migrations_create_a_balanced_double_entry_ledger() {
    let database_url = std::env::var("DATABASE_URL")
        .expect("DATABASE_URL must point to the CI PostgreSQL service");
    // The CI/local database is isolated too: create PayNexa's schema first,
    // then pin every pooled connection to it before running migrations.
    let mut setup = PgConnection::connect(&database_url).await.expect("connect for schema setup");
    sqlx::query("CREATE SCHEMA IF NOT EXISTS paynexa")
        .execute(&mut setup)
        .await
        .expect("create isolated PayNexa schema");
    setup.close().await.expect("close schema setup connection");

    let pool = PgPoolOptions::new()
        .after_connect(|conn, _meta| Box::pin(async move {
            sqlx::query("SET search_path TO paynexa, extensions")
                .execute(conn)
                .await?;
            Ok(())
        }))
        .connect(&database_url)
        .await
        .expect("connect to PostgreSQL in PayNexa schema");
    let schema: String = sqlx::query_scalar("select current_schema()")
        .fetch_one(&pool)
        .await
        .expect("check isolated schema");
    assert_eq!(schema, "paynexa");
    sqlx::migrate!().run(&pool).await.expect("apply PayNexa migrations");

    let org = format!("ledger-test-{}", uuid::Uuid::new_v4());
    let clearing: uuid::Uuid = sqlx::query_scalar(
        "insert into ledger_accounts (org, code, name, account_type) values ($1, 'clearing', 'Clearing', 'asset') returning id"
    ).bind(&org).fetch_one(&pool).await.expect("create clearing account");
    let payable: uuid::Uuid = sqlx::query_scalar(
        "insert into ledger_accounts (org, code, name, account_type) values ($1, 'payable', 'Payable', 'liability') returning id"
    ).bind(&org).fetch_one(&pool).await.expect("create payable account");

    let mut unbalanced = pool.begin().await.expect("begin unbalanced journal");
    let bad_journal: uuid::Uuid = sqlx::query_scalar(
        "insert into ledger_transactions (org, source_type, source_id, currency, amount_minor, description) values ($1, 'test', $2, 'KES', 100, 'unbalanced test') returning id"
    ).bind(&org).bind(uuid::Uuid::new_v4().to_string()).fetch_one(&mut *unbalanced).await.expect("create journal");
    sqlx::query("insert into ledger_entries (transaction_id, account_id, debit_minor) values ($1, $2, 100)")
        .bind(bad_journal).bind(clearing).execute(&mut *unbalanced).await.expect("insert debit");
    assert!(unbalanced.commit().await.is_err(), "database must reject an unbalanced journal");

    let mut balanced = pool.begin().await.expect("begin balanced journal");
    let good_journal: uuid::Uuid = sqlx::query_scalar(
        "insert into ledger_transactions (org, source_type, source_id, currency, amount_minor, description) values ($1, 'test', $2, 'KES', 100, 'balanced test') returning id"
    ).bind(&org).bind(uuid::Uuid::new_v4().to_string()).fetch_one(&mut *balanced).await.expect("create balanced journal");
    sqlx::query("insert into ledger_entries (transaction_id, account_id, debit_minor, credit_minor) values ($1, $2, 100, 0), ($1, $3, 0, 100)")
        .bind(good_journal).bind(clearing).bind(payable).execute(&mut *balanced).await.expect("insert balanced entries");
    balanced.commit().await.expect("balanced journal must commit");

    let count: i64 = sqlx::query_scalar("select count(*) from ledger_entries where transaction_id = $1")
        .bind(good_journal).fetch_one(&pool).await.expect("count journal entries");
    assert_eq!(count, 2);
    pool.close().await;
}

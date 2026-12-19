use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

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

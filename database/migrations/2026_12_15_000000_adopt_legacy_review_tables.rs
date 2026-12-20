use laravel::db::Transaction;

/// Adopts the two tables the TypeScript server already owns in production.
///
/// Every statement is idempotent: on a fresh database it creates the exact
/// Drizzle schema, and on the live database (where drizzle created these tables
/// without a Laravel `migrations` table) it is a no-op. Existing rows, ids and
/// indexes are left untouched.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        r#"CREATE TABLE IF NOT EXISTS "reviews" (
            "id" serial PRIMARY KEY NOT NULL,
            "owner" text NOT NULL,
            "repo" text NOT NULL,
            "pr" integer NOT NULL,
            "kind" text DEFAULT 'review' NOT NULL,
            "status" text DEFAULT 'queued' NOT NULL,
            "model" text,
            "served_model" text,
            "markdown" text,
            "score" text,
            "error" text,
            "github_comment_id" text,
            "head_sha" text,
            "started_at" timestamp with time zone,
            "finished_at" timestamp with time zone,
            "created_at" timestamp with time zone DEFAULT now() NOT NULL,
            "updated_at" timestamp with time zone DEFAULT now() NOT NULL
        )"#,
    )
    .statement()
    .await?;

    tx.query(r#"ALTER TABLE "reviews" ADD COLUMN IF NOT EXISTS "served_model" text"#)
        .statement()
        .await?;
    tx.query(r#"ALTER TABLE "reviews" ADD COLUMN IF NOT EXISTS "head_sha" text"#)
        .statement()
        .await?;
    tx.query(
        r#"CREATE INDEX IF NOT EXISTS "reviews_repo_pr_idx" ON "reviews" USING btree ("owner","repo","pr")"#,
    )
    .statement()
    .await?;
    tx.query(r#"CREATE INDEX IF NOT EXISTS "reviews_status_idx" ON "reviews" USING btree ("status")"#)
        .statement()
        .await?;
    tx.query(
        r#"CREATE INDEX IF NOT EXISTS "reviews_created_at_idx" ON "reviews" USING btree ("created_at")"#,
    )
    .statement()
    .await?;

    tx.query(
        r#"CREATE TABLE IF NOT EXISTS "review_queue_jobs" (
            "id" serial PRIMARY KEY NOT NULL,
            "key" text NOT NULL,
            "owner" text NOT NULL,
            "repo" text NOT NULL,
            "pr" integer NOT NULL,
            "state" text DEFAULT 'pending' NOT NULL,
            "attempts" integer DEFAULT 0 NOT NULL,
            "head_sha" text,
            "rerun_requested" boolean DEFAULT false NOT NULL,
            "run_after" timestamp with time zone DEFAULT now() NOT NULL,
            "last_error" text,
            "created_at" timestamp with time zone DEFAULT now() NOT NULL,
            "updated_at" timestamp with time zone DEFAULT now() NOT NULL,
            CONSTRAINT "review_queue_jobs_key_unique" UNIQUE("key")
        )"#,
    )
    .statement()
    .await?;

    tx.query(r#"ALTER TABLE "review_queue_jobs" ADD COLUMN IF NOT EXISTS "head_sha" text"#)
        .statement()
        .await?;
    tx.query(
        r#"ALTER TABLE "review_queue_jobs" ADD COLUMN IF NOT EXISTS "rerun_requested" boolean DEFAULT false NOT NULL"#,
    )
    .statement()
    .await?;
    tx.query(
        r#"CREATE INDEX IF NOT EXISTS "review_queue_jobs_state_run_after_idx" ON "review_queue_jobs" USING btree ("state","run_after")"#,
    )
    .statement()
    .await?;

    Ok(())
}

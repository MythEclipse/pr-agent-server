use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("agent_runs", |table| {
            table.id();
            table.string("label");
            table.string("kind").default("autofix");
            table.string("repo").nullable();
            table.integer("pr").nullable();
            table.string("status").default("running");
            table.string("model");
            table.string("served_model").nullable();
            table.string("tool_name").default("terminal");
            table.integer("max_turns").default(100);
            table.integer("turns_used").default(0);
            table.integer("tool_calls_count").default(0);
            table.big_integer("prompt_tokens").default(0);
            table.big_integer("completion_tokens").default(0);
            table.big_integer("total_tokens").default(0);
            table.text("prompt");
            table.text("final_response").nullable();
            table.text("error").nullable();
            table.timestamp("started_at");
            table.timestamp("finished_at").nullable();
            table.timestamps();

            table.index(["created_at", "id"]);
            table.index(["status"]);
            table.index(["repo", "pr"]);
        })
        .await?;

    tx.schema()
        .create("agent_run_steps", |table| {
            table.id();
            table.foreign_id("run_id").references("agent_runs").cascade_on_delete();
            table.integer("seq");
            table.integer("turn");
            table.string("step_type");
            table.string("tool_call_id").nullable();
            table.string("tool_name").nullable();
            table.text("command").nullable();
            table.text("content").nullable();
            table.integer("exit_code").nullable();
            table.boolean("timed_out").default(false);
            table.integer("truncated_bytes").default(0);
            table.integer("duration_ms").nullable();
            table.integer("prompt_tokens").nullable();
            table.integer("completion_tokens").nullable();
            table.timestamp("created_at");

            table.index(["run_id", "seq"]);
        })
        .await
}

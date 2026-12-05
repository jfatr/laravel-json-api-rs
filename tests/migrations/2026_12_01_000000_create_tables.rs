use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("users", |table| {
            table.id();
            table.string("name");
            table.string("email");
        })
        .await?;
    tx.schema()
        .create("posts", |table| {
            table.id();
            table.foreign_id("user_id").constrained();
            table.string("title");
            table.text("body").nullable();
            table.big_integer("view_count");
            table.boolean("published");
        })
        .await?;
    tx.schema()
        .create("comments", |table| {
            table.id();
            table.foreign_id("post_id").constrained();
            table.foreign_id("user_id").constrained();
            table.string("body");
        })
        .await?;
    // A key named like the count column of a countable sort, which reads its rows by
    // position (tests/countable_sort_key_name.rs).
    tx.schema()
        .create("tallies", |table| {
            table.big_integer("json_api_count_0").primary();
        })
        .await?;
    tx.schema()
        .create("marks", |table| {
            table.id();
            table.big_integer("tally_id");
        })
        .await
}

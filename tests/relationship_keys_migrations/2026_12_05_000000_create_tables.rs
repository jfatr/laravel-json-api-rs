use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("members", |table| {
            table.id();
            table.integer("code").nullable().unique();
            table.string("name");
        })
        .await?;
    tx.schema()
        .create("badges", |table| {
            table.id();
            table.integer("member_code").nullable();
            table.string("name");
        })
        .await
}

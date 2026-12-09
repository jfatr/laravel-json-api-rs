use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("users", |table| {
            table.string("foo_bar").nullable();
            table.string("_name").nullable();
            table.string("name_").nullable();
        })
        .await
}

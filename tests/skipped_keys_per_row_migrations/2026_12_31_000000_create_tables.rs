use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("sheets", |table| {
            table.id();
            table.string("first_note").nullable();
            table.string("second_note").nullable();
            table.string("third_note").nullable();
            table.string("fourth_note").nullable();
        })
        .await?;
    tx.schema()
        .create("cards", |table| {
            table.id();
            table.string("name");
            table.string("_name").nullable();
            table.string("foo_bar").nullable();
        })
        .await
}

use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("companies", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    tx.schema()
        .create("people", |table| {
            table.id();
            table.foreign_id("company_id").constrained();
            table.string("name");
        })
        .await?;
    tx.schema()
        .create("quotes", |table| {
            table.id();
            table.string("number");
        })
        .await?;
    tx.schema()
        .create("banks", |table| {
            table.id();
            table.string("iban");
            table.string("bankable_type").nullable();
            table.big_integer("bankable_id").nullable();
        })
        .await?;
    tx.schema()
        .create("badges", |table| {
            table.id();
            table.string("owner_type");
            table.big_integer("owner_id");
        })
        .await
}

use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("authors", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    tx.schema()
        .create("articles", |table| {
            table.id();
            table.foreign_id("author_id").nullable().constrained();
            table.foreign_id("editor_id").references("authors");
            table.string("title");
        })
        .await?;
    tx.schema()
        .create("tags", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    tx.schema()
        .create("article_tag", |table| {
            table.foreign_id("article_id").constrained();
            table.foreign_id("tag_id").constrained();
        })
        .await?;
    tx.schema()
        .create("notes", |table| {
            table.id();
            table.foreign_id("article_id").constrained();
            table.string("body");
        })
        .await
}

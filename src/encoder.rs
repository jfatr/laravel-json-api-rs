//! Compound documents: primary data, the include paths below it, and `included`.

use crate::document::Included;
use crate::query::IncludeTree;
use crate::schema::{Context, Resource, schema};
use serde_json::Value;

/// Load the relationships the first level of `tree` names into every model, one query each.
pub(crate) async fn load<M: Resource>(models: &mut [M], tree: &IncludeTree) -> laravel::Result<()> {
    let schema = schema::<M>();
    for (name, _) in tree.children() {
        if let Some(relationship) = schema.relationship_named(name) {
            relationship.inner.load(models).await?;
        }
    }
    Ok(())
}

/// Add the resources that `tree` reaches from `models`, which hold its first level, to
/// `included`.
pub(crate) async fn include<M: Resource>(
    models: &[M],
    tree: &IncludeTree,
    context: &Context,
    included: &mut Included,
) -> laravel::Result<()> {
    let schema = schema::<M>();
    for (name, children) in tree.children() {
        if let Some(relationship) = schema.relationship_named(name) {
            relationship
                .inner
                .include(models, children, context, included)
                .await?;
        }
    }
    Ok(())
}

/// The resource objects of `models` and the `included` member that `tree` asks for.
pub(crate) async fn compound<M: Resource>(
    mut models: Vec<M>,
    tree: &IncludeTree,
    context: &Context,
) -> laravel::Result<(Vec<Value>, Vec<Value>)> {
    load(&mut models, tree).await?;
    let schema = schema::<M>();
    let mut primary = models
        .iter()
        .map(|model| schema.resource_object(model, context))
        .collect::<laravel::Result<Vec<_>>>()?;
    let mut included = Included::default();
    include(&models, tree, context, &mut included).await?;
    let included = included.finish(&mut primary);
    let encode =
        |resource| serde_json::to_value(resource).map_err(|error| laravel::Error::new(500, error));
    Ok((
        primary
            .into_iter()
            .map(encode)
            .collect::<laravel::Result<_>>()?,
        included
            .into_iter()
            .map(encode)
            .collect::<laravel::Result<_>>()?,
    ))
}

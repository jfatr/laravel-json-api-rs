//! Compound documents: primary data, the include paths below it, and `included`.

use crate::document::{Included, ResourceObject};
use crate::query::IncludeTree;
use crate::relationship::{UnloadOne, identity};
use crate::schema::{Context, Resource, key_of, schema};
use laravel::http::Request;
use serde_json::Value;
use std::collections::HashSet;

/// Load the relationships the first level of `tree` names into every model, each constrained by
/// its related type's [`Resource::scope`] for the request, and check against their scope the
/// other relationships the models already hold, loaded by the application: those the response
/// shows, and the to-one relations it doesn't, which a computed attribute may still read. A
/// to-one relation whose resource the scope hides is unloaded once every relationship is checked,
/// and the includes load before the rest is checked, so two relationships over the same relation
/// each see the relation as the response holds it.
pub(crate) async fn load<M: Resource>(
    models: &mut [M],
    tree: &IncludeTree,
    request: &Request,
    context: &Context<'_>,
) -> laravel::Result<()> {
    let schema = schema::<M>();
    let named: HashSet<&str> = tree.children().map(|(name, _)| name).collect();
    let mut hidden = Vec::new();
    // The includes load first: a relationship over the same relation as another one checks the
    // relation as the loads leave it, and the unloads wait until every relationship is checked.
    for relationship in &schema.relationships {
        let name = relationship.name.as_str();
        if named.contains(name) {
            let holding = relationship
                .inner
                .load(
                    models,
                    name,
                    relationship.unload.is_some(),
                    request,
                    context,
                )
                .await?;
            unloads(&mut hidden, relationship.unload, holding);
        }
    }
    for relationship in &schema.relationships {
        let name = relationship.name.as_str();
        let holding = if named.contains(name) {
            continue;
        } else if context.wants(M::TYPE, name) {
            relationship
                .inner
                .check_loaded(
                    models,
                    name,
                    relationship.unload.is_some(),
                    request,
                    context,
                )
                .await?
        } else if relationship.unload.is_some() {
            relationship
                .inner
                .hidden_loaded(models, name, request, context)
                .await?
        } else {
            continue;
        };
        unloads(&mut hidden, relationship.unload, holding);
    }
    // An unload takes the relation out from under every relationship over it: one the response
    // shows, which read it loaded, reads `null`, as it would against the hidden resource.
    let mut held = Vec::new();
    for &(index, _) in &hidden {
        for relationship in &schema.relationships {
            let name = relationship.name.as_str();
            if (named.contains(name) || context.wants(M::TYPE, name))
                && relationship.inner.is_loaded(&models[index])
            {
                held.push((index, relationship));
            }
        }
    }
    for (index, unload) in hidden {
        unload(&mut models[index]);
    }
    for (index, relationship) in held {
        if !relationship.inner.is_loaded(&models[index]) {
            context.withhold(M::TYPE, identity(&models[index]), &relationship.name);
        }
    }
    Ok(())
}

/// Queue `unload` for the models at `holding`, which hold a resource the scope hides.
fn unloads<M>(
    hidden: &mut Vec<(usize, UnloadOne<M>)>,
    unload: Option<UnloadOne<M>>,
    holding: Vec<usize>,
) {
    if let Some(unload) = unload {
        hidden.extend(holding.into_iter().map(|index| (index, unload)));
    }
}

/// Add the resources that `tree` reaches from `models`, which hold its first level, to
/// `included`.
pub(crate) async fn include<M: Resource>(
    models: &[M],
    tree: &IncludeTree,
    request: &Request,
    context: &Context<'_>,
    included: &mut Included,
) -> laravel::Result<()> {
    let schema = schema::<M>();
    for (name, children) in tree.children() {
        if let Some(relationship) = schema.relationship_named(name) {
            relationship
                .inner
                .include(models, children, request, context, included)
                .await?;
        }
    }
    Ok(())
}

/// The resource objects of `models`, with the counts that `withCount` asks for, and the
/// `included` member that `tree` asks for.
///
/// `known` holds counts the caller already read, by relationship name, one per model in
/// order: the index reads a sorted relationship's count in the statement that orders the
/// page. Every other count runs its own query.
pub(crate) async fn compound<M: Resource>(
    mut models: Vec<M>,
    tree: &IncludeTree,
    request: &Request,
    context: &Context<'_>,
    known: &[(String, Vec<u64>)],
) -> laravel::Result<(Vec<Value>, Vec<Value>)> {
    // A model passed twice, such as by a custom action that joins two queries, is one resource,
    // where it first appears; a later copy loads and includes nothing.
    // A count the caller already read follows its model.
    let mut seen = HashSet::new();
    let first: Vec<bool> = models
        .iter()
        .map(|model| seen.insert(key_of(model).to_string()))
        .collect();
    // The rest of the response needs `first` alone.
    drop(seen);
    let known: Vec<(&String, Vec<u64>)> = known
        .iter()
        .map(|(name, counts)| {
            let counts = counts
                .iter()
                .zip(&first)
                .filter_map(|(count, first)| first.then_some(*count))
                .collect();
            (name, counts)
        })
        .collect();
    let mut first = first.into_iter();
    models.retain(|_| first.next().unwrap_or(false));
    load(&mut models, tree, request, context).await?;
    let schema = schema::<M>();
    // `Context` accepted only names that are countable relationships of the primary data's type,
    // or of one of its types when a polymorphic relationship holds it: this one may not count it.
    let mut counted = Vec::with_capacity(context.counts.len());
    for name in &context.counts {
        if let Some(relationship) = schema
            .relationship_named(name)
            .filter(|relationship| relationship.is_countable())
        {
            let counts = match known.iter().find(|(known, _)| *known == name) {
                Some((_, counts)) => counts.clone(),
                None => relationship.counts(&mut models, request).await?,
            };
            counted.push((relationship, counts));
        }
    }
    let mut primary = Vec::with_capacity(models.len());
    for (index, model) in models.iter().enumerate() {
        let mut object = schema.resource_object(model, context)?;
        let counts: Vec<_> = counted
            .iter()
            .map(|(relationship, counts)| (*relationship, counts[index]))
            .collect();
        schema.add_counts(&mut object, &counts, context);
        primary.push(object);
    }
    let mut included = Included::default();
    include(&models, tree, request, context, &mut included).await?;
    let included = included.finish(&mut primary);
    Ok((encode(primary), encode(included)))
}

fn encode(resources: Vec<ResourceObject>) -> Vec<Value> {
    // Not `collect`, which would reuse the allocation of the larger resource objects and hold it
    // until the response is sent.
    let mut values = Vec::with_capacity(resources.len());
    values.extend(resources.into_iter().map(ResourceObject::into_value));
    values
}

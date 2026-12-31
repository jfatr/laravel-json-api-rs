//! [`Server::resources`] lists what a server registers, for a test of the application that checks
//! a rule over all of its resources.

use laravel::model::model;
use laravel_json_api::{
    CursorPagination, PagePagination, Pagination, Resource, Resources, Schema, Server,
};

macro_rules! tag {
    ($name:ident, $kind:literal, $schema:expr) => {
        /// A row of the `tags` table.
        #[model(table = "tags")]
        pub struct $name {
            /// The key.
            pub id: i64,
            /// The name.
            pub name: String,
        }

        impl Resource for $name {
            const TYPE: &'static str = $kind;

            fn schema() -> Schema<Self> {
                $schema
            }
        }
    };
}

tag!(Whole, "whole", Schema::new());
tag!(
    Asked,
    "asked",
    Schema::new().paginate(PagePagination::new(15).only_when_requested())
);
tag!(
    Paged,
    "paged",
    Schema::new().paginate(PagePagination::new(300).max_size(250))
);
tag!(
    Scrolled,
    "scrolled",
    Schema::new().paginate(CursorPagination::new(20))
);
tag!(
    ScrolledWhenAsked,
    "scrolled-when-asked",
    Schema::new().paginate(CursorPagination::new(20).only_when_requested())
);

fn resources(server: &mut Resources<'_>) {
    server.resource::<Whole>();
    server.resource::<Asked>().destroy();
    server.resource::<Paged>();
    server.resource::<Scrolled>();
    server.resource::<ScrolledWhenAsked>();
}

#[test]
fn a_server_lists_its_resources_with_the_page_of_a_request_that_asks_for_none() {
    let listed: Vec<_> = Server::new("/api/v1")
        .resources(resources)
        .iter()
        .map(|resource| (resource.kind(), resource.default_page_size()))
        .collect();

    assert_eq!(
        listed,
        [
            ("whole", None),
            ("asked", None),
            // The default page never goes over the largest one that a request may ask for.
            ("paged", Some(250)),
            ("scrolled", Some(20)),
            ("scrolled-when-asked", None),
        ]
    );
}

#[test]
fn a_resource_tells_how_it_paginates() {
    let listed = Server::new("/").resources(resources);

    assert_eq!(listed[0].pagination(), None);
    assert_eq!(
        listed[1].pagination(),
        Some(&Pagination::from(
            PagePagination::new(15).only_when_requested()
        ))
    );
    assert!(matches!(
        listed[3].pagination(),
        Some(Pagination::Cursor(_))
    ));
}

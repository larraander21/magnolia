// Built-in TMDB primary catalog. Managed natively by Magnolia's TMDB client;
// disable this extension in Extensions -> Catalogs to replace TMDB with custom
// catalog extensions.
fn manifest() {
    #{
        name: "TMDB",
        version: "1.0.0",
        author: "Magnolia",
        type: "catalog",
        catalog_name: "TMDB",
        fields: []
    }
}

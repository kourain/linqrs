//! `migrations!`: the SQL files of a folder in the program.

use std::path::Path;

use proc_macro2::TokenStream;
use quote::quote;
use syn::LitStr;

/// What cargo tells about the package that is compiled.
pub struct Package {
    pub root: String,
    /// Whether it has a build script.
    pub has_build_script: bool,
}

impl Package {
    pub fn current() -> Self {
        Package {
            root: std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default(),
            has_build_script: std::env::var_os("OUT_DIR").is_some(),
        }
    }
}

pub fn expand(folder: &LitStr, package: &Package) -> syn::Result<TokenStream> {
    let error = |message: String| syn::Error::new(folder.span(), message);
    let name = folder.value();
    let path = Path::new(&package.root).join(&name);
    let files = std::fs::read_dir(&path).map_err(|cause| error(format!("cannot read the folder `{}`: {cause}. Create it, and `cargo linqrs migrations add` writes into it", path.display())))?;
    // Without it, cargo does not compile the program again for a new file, which would miss a migration.
    if !package.has_build_script || !is_watched(Path::new(&package.root), &name) {
        return Err(error(format!("cargo has to watch the folder for new migrations: put `println!(\"cargo::rerun-if-changed={name}\");` into `fn main()` of a `build.rs` beside Cargo.toml")));
    }

    let (mut migrations, mut downs) = (Vec::new(), Vec::new());
    for file in files {
        let file = file.map_err(|cause| error(format!("cannot read the folder `{}`: {cause}", path.display())))?.path();
        if file.extension().is_none_or(|extension| extension != "sql") {
            continue;
        }
        let (Some(id), Some(file)) = (file.file_stem().and_then(|id| id.to_str()), file.to_str()) else {
            return Err(error(format!("the name of `{}` is no Unicode", file.display())));
        };
        match id.strip_suffix(".down") {
            Some(id) => downs.push((id.to_owned(), file.to_owned())),
            None => migrations.push((id.to_owned(), file.to_owned())),
        }
    }
    migrations.sort();
    if let Some((id, _)) = downs.iter().find(|(id, _)| !migrations.iter().any(|(other, _)| other == id)) {
        return Err(error(format!("`{id}.down.sql` takes back a migration that is not there: `{id}.sql`")));
    }
    let migrations = migrations.iter().map(|(id, file)| {
        let down = downs.iter().filter(|(other, _)| other == id).map(|(_, file)| quote!(.with_down(::core::include_str!(#file))));
        quote!(::linqrs::query::Migration::new(#id, ::core::include_str!(#file)) #(#down)*)
    });
    Ok(quote!(&[#(#migrations),*]))
}

/// Whether the build script, if it is `build.rs`, tells cargo to watch the folder, as one that names
/// nothing to watch does for the whole package.
fn is_watched(root: &Path, folder: &str) -> bool {
    std::fs::read_to_string(root.join("build.rs")).map_or(true, |script| !script.contains("rerun-if-") || script.contains(folder))
}

#[cfg(test)]
mod tests {
    use proc_macro2::Span;

    use super::*;

    #[test]
    fn the_files_of_the_folder_come_in_the_order_of_their_names() {
        let root = std::env::temp_dir().join(format!("linqrs-migrations-{}", std::process::id()));
        std::fs::create_dir_all(root.join("migrations")).unwrap();
        for name in ["2_b.sql", "1_a.sql", "1_a.down.sql", "readme.md"] {
            std::fs::write(root.join("migrations").join(name), "SELECT 1").unwrap();
        }
        let run = |folder: &str, has_build_script| {
            let package = Package { root: root.to_str().unwrap().to_owned(), has_build_script };
            expand(&LitStr::new(folder, Span::call_site()), &package).map(|tokens| tokens.to_string()).map_err(|error| error.to_string())
        };
        let found = run("migrations", true).unwrap();
        let (a, b) = (found.find("\"1_a\"").unwrap(), found.find("\"2_b\"").unwrap());
        assert!(a < b && !found.contains("readme"), "{found}");
        assert!(found[a..b].contains("with_down") && !found[b..].contains("with_down") && !found.contains("\"1_a.down\""), "{found}");
        std::fs::write(root.join("migrations/3_c.down.sql"), "SELECT 1").unwrap();
        assert!(run("migrations", true).unwrap_err().contains("`3_c.down.sql` takes back a migration that is not there"));
        std::fs::remove_file(root.join("migrations/3_c.down.sql")).unwrap();
        assert!(run("migrations", false).unwrap_err().contains("cargo::rerun-if-changed=migrations"));
        assert!(run("missing", true).unwrap_err().contains("cannot read the folder"));

        std::fs::write(root.join("build.rs"), "println!(\"cargo::rerun-if-changed=other\");").unwrap();
        assert!(run("migrations", true).unwrap_err().contains("cargo has to watch"));
        std::fs::write(root.join("build.rs"), "println!(\"cargo::rerun-if-changed=migrations\");").unwrap();
        assert!(run("migrations", true).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }
}

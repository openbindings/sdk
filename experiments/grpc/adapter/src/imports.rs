//! Public imports, made direct before the pool builder sees the set.
//!
//! A file sees what it imports and, through each import, everything that import passes on
//! with `import public`, over any number of links. prost-reflect 0.16.5 follows one public
//! link and then stops: its walk continues only into files it has already met. A type two
//! links away is then refused by its full name, or a relative name binds to a type of the
//! same name in an outer package. Over a cycle of public imports the same walk never ends.
//!
//! [`make_direct`] gives every file a direct import of each file it sees and drops the public
//! marks. What each file sees is unchanged, and the builder has no public link left to walk.
//! Only the import lists handed to the builder change; nothing here reads or resolves a name.
use std::collections::{BTreeSet, HashMap, HashSet};

use prost_types::FileDescriptorProto;

use crate::error::ResolveError;

/// Implementation bound on the names copied below, in bytes. A chain of public imports passes
/// on ever longer lists, so a small set could otherwise ask for quadratic memory.
const MAX_COPIED_BYTES: usize = 16 * 1024 * 1024;
const OVER_BOUND: &str = "a descriptor set whose public imports, written out as direct imports, \
     exceed this adapter's bound";

/// Leaves an import that names no file in the set for the pool builder to refuse, and refuses
/// a public mark on no import and files that import one another in a cycle.
pub(crate) fn make_direct(files: &mut [FileDescriptorProto]) -> Result<(), ResolveError> {
    let added = {
        let by_name: HashMap<&str, usize> = (files.iter().enumerate())
            .map(|(index, file)| (file.name(), index))
            .collect();
        // Per file, each import as its place in the import list and the file it names.
        let imports: Vec<Vec<(usize, usize)>> = (files.iter())
            .map(|file| {
                (file.dependency.iter().enumerate())
                    .filter_map(|(place, name)| Some((place, *by_name.get(name.as_str())?)))
                    .collect()
            })
            .collect();

        let mut copied = 0;
        // Per file, what an importer of it also sees.
        let mut passed_on: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); files.len()];
        let mut added: Vec<Vec<String>> = vec![Vec::new(); files.len()];
        for index in imports_first(files, &imports)? {
            let public = public_places(&files[index])?;
            let mut passes = BTreeSet::new();
            let mut seen: BTreeSet<usize> = imports[index].iter().map(|&(_, file)| file).collect();
            for &(place, import) in &imports[index] {
                let public = public.contains(&place);
                if public {
                    passes.insert(import);
                }
                for &file in &passed_on[import] {
                    let name = files[file].name();
                    copied += size_of::<String>() + name.len();
                    if copied > MAX_COPIED_BYTES {
                        return Err(ResolveError::NotCovered(OVER_BOUND));
                    }
                    if public {
                        passes.insert(file);
                    }
                    if seen.insert(file) {
                        added[index].push(name.to_owned());
                    }
                }
            }
            passed_on[index] = passes;
        }
        added
    };
    for (file, added) in files.iter_mut().zip(added) {
        // Appended, so the places `weak_dependency` names still hold.
        file.dependency.extend(added);
        file.public_dependency.clear();
    }
    Ok(())
}

/// The places in `file`'s import list that it marks public.
fn public_places(file: &FileDescriptorProto) -> Result<HashSet<usize>, ResolveError> {
    (file.public_dependency.iter())
        .map(|&place| {
            usize::try_from(place)
                .ok()
                .filter(|&place| place < file.dependency.len())
                .ok_or_else(|| {
                    ResolveError::Descriptor(format!(
                        "file {:?} marks import {place} public and has no such import",
                        file.name()
                    ))
                })
        })
        .collect()
}

/// Every file after its imports, with no recursion, since the set is untrusted.
fn imports_first(
    files: &[FileDescriptorProto],
    imports: &[Vec<(usize, usize)>],
) -> Result<Vec<usize>, ResolveError> {
    let mut waiting: Vec<usize> = imports.iter().map(Vec::len).collect();
    let mut importers: Vec<Vec<usize>> = vec![Vec::new(); files.len()];
    for (index, imports) in imports.iter().enumerate() {
        for &(_, import) in imports {
            importers[import].push(index);
        }
    }
    let mut ordered: Vec<usize> = (0..files.len())
        .filter(|&file| waiting[file] == 0)
        .collect();
    let mut next = 0;
    while let Some(&file) = ordered.get(next) {
        next += 1;
        for &importer in &importers[file] {
            waiting[importer] -= 1;
            if waiting[importer] == 0 {
                ordered.push(importer);
            }
        }
    }
    match waiting.iter().position(|&count| count > 0) {
        None => Ok(ordered),
        Some(file) => Err(ResolveError::Descriptor(format!(
            "file {:?} is in or behind a cycle of imports",
            files[file].name()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor;

    /// `imports` marks a public import with `+`.
    fn file(name: &str, imports: &[&str]) -> FileDescriptorProto {
        let public = |(place, import): (i32, &&str)| import.starts_with('+').then_some(place);
        FileDescriptorProto {
            name: Some(name.into()),
            syntax: Some("proto3".into()),
            public_dependency: (0..).zip(imports).filter_map(public).collect(),
            dependency: (imports.iter())
                .map(|import| import.trim_start_matches('+').to_owned())
                .collect(),
            ..Default::default()
        }
    }

    fn direct(mut files: Vec<FileDescriptorProto>) -> Result<Vec<String>, ResolveError> {
        make_direct(&mut files)?;
        assert!(files.iter().all(|file| file.public_dependency.is_empty()));
        Ok((files.iter())
            .map(|file| format!("{}: {}", file.name(), file.dependency.join(" ")))
            .collect())
    }

    /// Files are listed importers first, since a set may hold them in any order.
    #[test]
    fn every_public_link_is_followed_and_no_private_one() {
        let seen = direct(vec![
            file("top", &["a", "other"]),
            file("a", &["+b", "hidden"]),
            file("b", &["+c"]),
            file("c", &["+d", "behind"]),
            file("d", &[]),
            file("behind", &[]),
            file("hidden", &["+behind"]),
            file("other", &["d"]),
        ])
        .expect("a valid set");
        assert_eq!(
            seen,
            [
                "top: a other b c d",
                "a: b hidden c d behind",
                "b: c d",
                "c: d behind",
                "d: ",
                "behind: ",
                "hidden: behind",
                "other: d",
            ]
        );
    }

    /// Two public paths to one file add it once, and an existing direct import is not repeated.
    #[test]
    fn a_file_is_imported_once() {
        let seen = direct(vec![
            file("far", &[]),
            file("left", &["+far"]),
            file("right", &["+far"]),
            file("both", &["left", "right"]),
            file("all", &["far", "left", "right"]),
        ])
        .expect("a valid set");
        assert_eq!(seen[3..], ["both: left right far", "all: far left right"]);
    }

    /// Unchanged, prost-reflect 0.16.5 overflows the stack on the public cycles.
    #[test]
    fn a_cycle_is_refused_before_the_builder_walks_it() {
        for files in [
            vec![file("a", &["+a"])],
            vec![file("a", &["+b"]), file("b", &["+a"])],
            vec![file("a", &["b"]), file("b", &["a"])],
        ] {
            let error = descriptor::build(prost_types::FileDescriptorSet { file: files })
                .expect_err("a cycle");
            assert!(
                matches!(&error, ResolveError::Descriptor(why) if why.contains("cycle")),
                "{error}"
            );
        }
    }

    #[test]
    fn a_public_mark_on_no_import_and_a_missing_file_are_refused() {
        for place in [-1, 1] {
            let mut marked = file("a", &["b"]);
            marked.public_dependency = vec![place];
            let error = descriptor::build(prost_types::FileDescriptorSet {
                file: vec![file("b", &[]), marked],
            })
            .expect_err("no such import");
            assert!(matches!(error, ResolveError::Descriptor(_)), "{error}");
        }
        let error = descriptor::build(prost_types::FileDescriptorSet {
            file: vec![file("a", &["+gone"])],
        })
        .expect_err("a missing file");
        assert!(error.to_string().contains("gone"), "{error}");
    }

    /// Each layer's two files publicly import both files of the next, so the paths double with
    /// every layer. The last file imports them all, which is where walking every path hurts.
    #[test]
    fn paths_that_double_at_every_layer_cost_no_more_than_their_files() {
        const LAYERS: usize = 60;
        let mut files = Vec::new();
        for layer in 0..LAYERS {
            let next = [format!("+l{}", layer + 1), format!("+r{}", layer + 1)];
            let next: &[&str] = if layer + 1 < LAYERS {
                &[&next[0], &next[1]]
            } else {
                &[]
            };
            files.push(file(&format!("l{layer}"), next));
            files.push(file(&format!("r{layer}"), next));
        }
        let names: Vec<String> = files.iter().map(|file| file.name().to_owned()).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        files.push(file("top", &names));
        descriptor::build(prost_types::FileDescriptorSet { file: files }).expect("a valid set");
    }

    #[test]
    fn a_chain_that_would_copy_too_much_is_not_covered() {
        let mut files = vec![file("f0", &[])];
        for link in 1..2_000 {
            files.push(file(&format!("f{link}"), &[&format!("+f{}", link - 1)]));
        }
        let error = make_direct(&mut files).expect_err("over the bound");
        assert_eq!(error, ResolveError::NotCovered(OVER_BOUND));
    }
}

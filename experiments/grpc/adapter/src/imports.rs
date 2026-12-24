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

use crate::{editions::File, error::ResolveError};

/// Implementation bound on the names copied below, in bytes. A chain of public imports passes
/// on ever longer lists, so a small set could otherwise ask for quadratic memory.
const MAX_COPIED_BYTES: usize = 16 * 1024 * 1024;
/// Implementation bound on the work the pool builder does over imports: for each import of
/// each file it looks up every import of the imported file. A set can ask for that much with
/// no public import at all, by listing the same direct imports itself, so every set is held
/// to it. 20 million take about 0.4 s.
const MAX_IMPORT_LOOKUPS: usize = 20_000_000;
const OVER_BOUND: &str = "a descriptor set whose public imports, written out as direct imports, \
     exceed this adapter's bound";
const OVER_WORK: &str = "a descriptor set whose files import too many files that import many";

/// Skips an import that names no file in the set, of which [`crate::undeclared`] leaves
/// none, and refuses a public mark on no import and files that import one another in a cycle.
/// `found` names, for each file, more files to import. They may close a cycle, which the
/// builder does not mind once no import is public.
pub(crate) fn make_direct(
    files: &mut [File],
    found: &[BTreeSet<usize>],
) -> Result<(), ResolveError> {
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

        for file in files.iter() {
            check_weak_places(file)?;
        }
        let mut copied = 0;
        // Per file, what an importer of it also sees.
        let mut passed_on: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); files.len()];
        let mut added: Vec<Vec<usize>> = vec![Vec::new(); files.len()];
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
                        added[index].push(file);
                    }
                }
            }
            passed_on[index] = passes;
            let found = found.get(index).into_iter().flatten().copied();
            added[index].extend(found.filter(|&file| file != index && !seen.contains(&file)));
        }
        let imported = |file: usize| files[file].dependency.len() + added[file].len();
        let mut lookups = 0usize;
        for (direct, added) in imports.iter().zip(&added) {
            for import in direct
                .iter()
                .map(|&(_, file)| file)
                .chain(added.iter().copied())
            {
                lookups = lookups.saturating_add(imported(import));
            }
        }
        if lookups > MAX_IMPORT_LOOKUPS {
            return Err(ResolveError::NotCovered(OVER_WORK));
        }
        let names = |added: &Vec<usize>| -> Vec<String> {
            (added.iter())
                .map(|&file| files[file].name().to_owned())
                .collect()
        };
        added.iter().map(names).collect::<Vec<_>>()
    };
    for (file, added) in files.iter_mut().zip(added) {
        // Appended, so the places `weak_dependency` names still hold.
        file.dependency.extend(added);
        file.public_dependency.clear();
    }
    Ok(())
}

/// A weak mark means nothing here, but one on no import is invalid, and would come to name
/// an import appended to the list.
fn check_weak_places(file: &File) -> Result<(), ResolveError> {
    let imports = file.dependency.len();
    match (file.weak_dependency.iter())
        .find(|&&place| usize::try_from(place).map_or(true, |place| place >= imports))
    {
        None => Ok(()),
        Some(place) => Err(ResolveError::Descriptor(format!(
            "file {:?} marks import {place} weak and has no such import",
            file.name()
        ))),
    }
}

/// The places in `file`'s import list that it marks public.
fn public_places(file: &File) -> Result<HashSet<usize>, ResolveError> {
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
    files: &[File],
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
    use crate::{
        descriptor,
        editions::{Field, Message},
    };

    /// `imports` marks a public import with `+`.
    fn file(name: &str, imports: &[&str]) -> File {
        let public = |(place, import): (i32, &&str)| import.starts_with('+').then_some(place);
        File {
            name: Some(name.into()),
            syntax: Some("proto3".into()),
            public_dependency: (0..).zip(imports).filter_map(public).collect(),
            dependency: (imports.iter())
                .map(|import| import.trim_start_matches('+').to_owned())
                .collect(),
            ..Default::default()
        }
    }

    fn direct(mut files: Vec<File>) -> Result<Vec<String>, ResolveError> {
        make_direct(&mut files, &[])?;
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
            let error = descriptor::build_files(files).expect_err("a cycle");
            assert!(
                matches!(&error, ResolveError::Descriptor(why) if why.contains("cycle")),
                "{error}"
            );
        }
    }

    #[test]
    fn a_public_mark_on_no_import_is_refused() {
        for place in [-1, 1] {
            let mut marked = file("a", &["b"]);
            marked.public_dependency = vec![place];
            let error =
                descriptor::build_files(vec![file("b", &[]), marked]).expect_err("no such import");
            assert!(matches!(error, ResolveError::Descriptor(_)), "{error}");
        }
    }

    /// `middle` imports a file the set lacks, before the one it passes on to `top`. The method
    /// that needs a type of the first is refused, and `top` still finds what `middle` made
    /// visible.
    #[test]
    fn a_missing_file_refuses_only_the_methods_that_need_its_types() {
        let declaring = |mut file: File, message: &str, of: &str| {
            file.message_type = vec![Message {
                name: Some(message.into()),
                field: vec![Field {
                    name: Some("held".into()),
                    number: Some(1),
                    label: Some(1),
                    r#type: Some(11),
                    type_name: Some(format!(".{of}")),
                    ..Default::default()
                }],
                ..Default::default()
            }];
            file.service = vec![prost_types::ServiceDescriptorProto {
                name: Some(format!("{message}Service")),
                method: vec![prost_types::MethodDescriptorProto {
                    name: Some("Get".into()),
                    input_type: Some(format!(".{message}")),
                    output_type: Some(format!(".{message}")),
                    ..Default::default()
                }],
                ..Default::default()
            }];
            file
        };
        let pool = descriptor::build_files(vec![
            declaring(file("base", &[]), "Base", "Base"),
            declaring(file("middle", &["+gone", "+base"]), "Middle", "Gone"),
            declaring(file("top", &["middle"]), "Top", "Base"),
            declaring(file("other", &["middle"]), "Other", "Middle"),
        ])
        .expect("the rest of the set");
        let usable = |selector: &str| {
            descriptor::method(&pool, selector).and_then(|method| descriptor::check_range(&method))
        };
        assert_eq!(usable("BaseService/Get"), Ok(()));
        assert_eq!(usable("TopService/Get"), Ok(()));
        for selector in ["MiddleService/Get", "OtherService/Get"] {
            let error = usable(selector).expect_err(selector);
            assert!(error.to_string().contains("declares"), "{error}");
        }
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
        descriptor::build_files(files).expect("a valid set");
    }

    #[test]
    fn a_chain_that_would_copy_too_much_is_not_covered() {
        let mut files = vec![file("f0", &[])];
        for link in 1..2_000 {
            files.push(file(&format!("f{link}"), &[&format!("+f{}", link - 1)]));
        }
        let error = make_direct(&mut files, &[]).expect_err("over the bound");
        assert_eq!(error, ResolveError::NotCovered(OVER_BOUND));
    }

    /// 20 KB of chained public imports, and the same imports written out as direct ones:
    /// each keeps the library alone busy for seconds.
    #[test]
    fn a_set_that_would_take_too_much_work_is_not_covered() {
        const FILES: usize = 1_000;
        let names: Vec<String> = (0..FILES).map(|index| format!("f{index}")).collect();
        let chained = |index: usize| match index {
            0 => file("f0", &[]),
            _ => file(&names[index], &[&format!("+f{}", index - 1)]),
        };
        let written_out = |index: usize| {
            let earlier: Vec<&str> = names[..index].iter().map(String::as_str).collect();
            file(&names[index], &earlier)
        };
        for mut files in [
            (0..FILES).map(chained).collect::<Vec<_>>(),
            (0..FILES).map(written_out).collect(),
        ] {
            let error = make_direct(&mut files, &[]).expect_err("over the bound");
            assert_eq!(error, ResolveError::NotCovered(OVER_WORK));
        }
    }

    /// Without the check before anything is appended, the place names the appended import.
    #[test]
    fn a_weak_mark_past_the_end_is_refused_though_imports_are_appended() {
        for place in [-1, 1] {
            let mut marked = file("top", &["a"]);
            marked.weak_dependency = vec![place];
            let mut files = vec![marked, file("a", &["+b"]), file("b", &[])];
            let error = make_direct(&mut files, &[]).expect_err("no such import");
            assert!(matches!(error, ResolveError::Descriptor(_)), "{error}");
        }
        let mut marked = file("top", &["a"]);
        marked.weak_dependency = vec![0];
        make_direct(&mut [marked, file("a", &["+b"]), file("b", &[])], &[]).expect("a valid mark");
    }
}

//! The install methods: what each has installed, and the commands that
//! install one more item.

pub mod appimage;
pub mod apt;
pub mod flatpak;
pub mod snap;
pub mod tools;

use std::collections::BTreeSet;

use crate::{Action, Context, Item, Kind, Software};

/// One way of installing software.
pub trait Method {
    /// The kinds of item it installs.
    fn kinds(&self) -> &'static [Kind];

    /// The names of what is installed of `kind`. An error when the method's
    /// program could not be asked, for instance because it is not
    /// installed.
    fn installed(&self, kind: Kind, software: &Software, context: &Context) -> Result<BTreeSet<String>, String>;

    /// Whether something of `kind` the store does not declare is worth
    /// reporting. Not for system sources, which every machine has plenty
    /// of.
    fn reports_extra(&self, kind: Kind) -> bool {
        let _ = kind;
        true
    }

    /// Installing one declared item.
    fn install(&self, item: &Item, software: &Software, context: &Context) -> Action;
}

struct Recipes;

impl Method for Recipes {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Recipe]
    }

    fn installed(&self, _kind: Kind, software: &Software, context: &Context) -> Result<BTreeSet<String>, String> {
        Ok(software
            .recipes
            .iter()
            .filter(|recipe| recipe.installed(context))
            .map(|recipe| recipe.name.clone())
            .collect())
    }

    fn reports_extra(&self, _kind: Kind) -> bool {
        false
    }

    fn install(&self, item: &Item, software: &Software, context: &Context) -> Action {
        match software.recipes.iter().find(|recipe| recipe.name == item.name) {
            Some(recipe) => recipe.plan(context),
            None => Action { item: item.clone(), commands: Vec::new() },
        }
    }
}

/// The method that installs items of `kind`.
pub fn method(kind: Kind) -> &'static dyn Method {
    const METHODS: [&dyn Method; 6] =
        [&apt::Apt, &snap::Snap, &flatpak::Flatpak, &appimage::AppImages, &tools::Tools, &Recipes];
    METHODS.into_iter().find(|method| method.kinds().contains(&kind)).unwrap_or(&Recipes)
}

/// The actions that install `missing`, in the order given, which should be
/// the store's install order (sources before what comes from them).
pub fn plan(software: &Software, missing: &[Item], context: &Context) -> Vec<Action> {
    let mut actions: Vec<Action> =
        missing.iter().map(|item| method(item.kind).install(item, software, context)).collect();
    apt::refresh_first(&mut actions);
    actions
}

/// The non-empty lines' first words, after `skip` header lines.
pub(crate) fn first_words(text: &str, skip: usize) -> BTreeSet<String> {
    text.lines().skip(skip).filter_map(|line| line.split_whitespace().next()).map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_its_method() {
        for kind in Kind::ALL {
            assert!(method(kind).kinds().contains(&kind), "{kind:?}");
        }
    }
}

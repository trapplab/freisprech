//! Licences of the backends and models, shown next to them in the settings.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct License {
    /// Short name, as SPDX has it where possible.
    pub name: &'static str,
    /// Where the component states its licence.
    pub url: &'static str,
}

//! Organisations- und Fallmodell der heterarchischen Arbeitsorganisation.
//!
//! Das Modell macht die Organisation von BIZ-01 zu Daten: Ziele, Rollen,
//! Budgets, Regeln, Stakeholder, Risiken, Fristen und Entscheidungsverant-
//! wortung sind versionierte Core-Artefakte. Der Core kennt dabei keine
//! konkrete Organisation; er prüft nur die Trennung der Zuständigkeiten und
//! die Existenz der Verweise.
//!
//! Der zweite Teil ist das epistemische Register aus BIZ-02. Ein Fall bündelt
//! eine Angelegenheit mit den Aussagen, die zu ihr vorliegen, und trennt
//! bestätigte Anforderungen, Annahmen, abgeleitete Hypothesen und offene
//! Fragen. Diese Trennung ist überprüfbar: Jede Art verlangt eigene
//! Nachweise, und die Prüfung eines Falls benennt, was der Planung fehlt.
//!
//! Beide Teile nutzen die vorhandene Persistenz, die Artefaktvalidierung und
//! die Schutzstufen des Core. Sie führen kein zweites Gedächtnis und keine
//! eigene Rollenverwaltung ein.

mod contracts;
mod records;
mod service;

/// Betriebliche Prozesskette über Artefakte.
pub mod process;

#[cfg(test)]
mod tests;

pub use contracts::*;
pub use service::{CaseService, OrganisationService};

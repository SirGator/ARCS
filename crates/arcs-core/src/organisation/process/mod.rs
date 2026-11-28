//! Betriebliche Prozesskette über Artefakte.
//!
//! Die Vorlage beschreibt die Stufen und ihre Bedingungen, die Ausführung
//! den tatsächlichen Fortschritt. Beide sind gewöhnliche Core-Artefakte und
//! damit versioniert, nachvollziehbar und nach einem Neustart wieder lesbar.
//!
//! Die Kette hängt an zwei bereits vorhandenen Verträgen: dem epistemischen
//! Register des Falls (ein Lauf beginnt nur bei einem planungsreifen Fall)
//! und dem Budgetkonzept der kontrollierten Autonomie (ein Lauf überschreitet
//! keine bestehende Budgetgrenze).

mod contracts;
mod records;
mod service;

#[cfg(test)]
mod tests;

pub use contracts::*;
pub use service::ProcessService;

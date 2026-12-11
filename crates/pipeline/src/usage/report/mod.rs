//! Pure view types, document building, JSON conversion and text output of `gal usage report`.
//!
//! The report reads published records only. It never collects native evidence, never
//! reprices, and never rewrites a record. Argument parsing and process exit mapping stay in
//! `gal-cli`.

use std::collections::btree_map::Entry;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use dispatch::quota::{
    AccountIdentityCheck, Acquisition, BillingMode, Freshness, QuotaAmount, QuotaIdentity,
    QuotaLimit, QuotaObservation, QuotaRuntime, QuotaSnapshot, QuotaUnit, QuotaWindow,
    UnlimitedBasis, Utilization, UtilizationDirection, UtilizationScale, WindowKind,
};
use dispatch::usage::{Availability, MoneyAmount, MoneyKind, MoneyUnit, UsageCategory};
use serde_json::{json, Value};

use super::assessment::{
    assess, Assessment, AssessmentRecord, BasisAssessment, BasisKey, Completeness, Outcome,
};
use super::quota::{return_reference, QuotaObservationRecord, QuotaRecordError, QuotaRevision};
use super::reconcile::{
    Allocation, Amount, Basis, Contribution, Coverage, ElapsedSummary, MetricKey, Reconciliation,
    Subtotal, TaskKey, Totals, Treatment, TOKEN_CATEGORIES,
};
use super::store::{record_digest, StoreError, UsageStore};
use super::{ObservationDigest, StoredRecord, UsageSnapshot};

pub mod collect;
pub mod document;
pub mod judgment;
pub mod render;
pub mod views;

pub use collect::*;
pub use document::*;
pub use judgment::*;
pub use render::*;
pub use views::*;

//! The publication records: the targets file and the queue request (`CIDO-PUBLICATION-CUT.md`
//! section 3.2). A rewrite of the shell helpers of `nixdeploy-publication.sh`; the reading of
//! the signed pointer and the queue write are a later slice.

pub mod descriptor;
pub mod hostname;
pub mod json;
pub mod record;

pub use descriptor::{run_descriptor, run_partial, run_targets_hosts, run_targets_planes};
pub use hostname::run_foreign_hostname;
pub use record::run_record;

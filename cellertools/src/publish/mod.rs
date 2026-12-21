//! The publication of built bundles (`CIDO-PUBLICATION-CUT.md` sections 3.1 and 3.2): the records
//! (the targets file and the queue request, a rewrite of the shell helpers of
//! `nixdeploy-publication.sh`), the cache-writer lease, the push of realized closures into the fleet
//! Celler cache, and the seeding of a commit's flake inputs into that cache. The implemented
//! publication subcommands are `record`, `foreign-hostname`, `descriptor`, `targets-hosts`,
//! `targets-planes`, `partial`, `push-realized`, `seed`, `pin`, `mirror-request`, `apply-plan`
//! and `queue`.

pub mod descriptor;
pub mod hostname;
pub mod json;
pub mod lease;
pub mod mirror;
pub mod pin;
pub mod plan;
pub mod queue;
pub mod realized;
pub mod record;
pub mod seed;

pub use descriptor::{run_descriptor, run_partial, run_targets_hosts, run_targets_planes};
pub use hostname::run_foreign_hostname;
pub use mirror::run_mirror_request;
pub use pin::run_pin;
pub use plan::run_apply_plan;
pub use queue::run_queue;
pub use record::run_record;

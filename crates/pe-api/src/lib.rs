//! pe-api (WS-api, @api-eng). WorldApi (seam S6): one typed in-process API over the live world, for MCP, the
//! inspector and pe-app. Specification: docs/spec/api.md. The trait and its types are `pe_seams::world_api`.
//!
//! - `versions`: the per-connection table of versions seen, behind the default `if_version` (spec 4.2).
//! - `rate`: the per-principal token bucket (spec 9.3).
//! - `stream`: the change stream with cursors and retention, behind `watch` (spec 5.4, 9.1).
//! - `changes`: what became of each entry, from the change record beside S5 (spec 5.3.2, 9.1).
//! - `queue`: the bounded edit queue between the handlers and the simulation thread (spec 9.2).
//! - `api`: query and apply for one caller over pe-world (spec 5.2, 5.3, 9.2).
//! - `outcome`: a change's dry run on pe-world, and pe-world's outcomes and refusals as the API's (spec 5.3).
//! - `edit`: resolved edits to pe-world's edit payload (spec 9.2, 11).
//! - `world`: the snapshot port over pe-world's published frame, values in the API's JSON forms (spec 4.4).
//! - `ports`: the snapshot port pe-app implements over pe-world (spec 3, 11).
//! - `query`: references, paths, selectors, paging and projection over one snapshot (spec 5.2).
//! - `strict`: unknown fields in ops are refused, not ignored.
//! - `resolve`: a transaction to explicit edits against its base snapshot (spec 5.3, 9.2 step 2).
//! - `builds`: the build port pe-app gives pe-api over the machine's build service (spec 7.1).
//! - `children`: which children of an object a caller knows of, for its deletes (spec 4.2).
//! - `looked`: what somebody read that only others have the newest state of (world-model.md 3.5c).
//! - `left`: a change whose place the player left before it settled there (spec 5.3.2a).
//! - `pages`: the worlds that lists are being read from, page by page (spec 5.2).
//! - `part`: what one player has of the world, by the map of cells and the signed presences (spec 5.2.1).
//! - `reach`: a world of which only a part is here, and what an answer says of the rest (spec 5.2).
//! - `shaders`: the port to the program that reads players' shaders (spec 7.2).
//! - `resend`: the re-send backstop's work on one transaction (spec 9.4); its state is in `changes`.

pub mod api;
pub mod builds;
pub mod capture;
pub mod changes;
pub mod children;
pub mod colour;
pub mod edit;
pub mod follow;
pub mod history;
pub mod left;
mod links;
pub mod looked;
pub mod names;
mod notes;
pub mod outcome;
pub mod pages;
pub mod part;
pub mod ports;
pub mod query;
pub mod queue;
pub mod rate;
pub mod reach;
pub mod removal;
pub mod resend;
pub mod resolve;
pub mod schema;
pub mod seen;
pub mod settling;
pub mod shaders;
pub mod stream;
pub mod strict;
pub mod versions;
pub mod watch;
pub mod world;

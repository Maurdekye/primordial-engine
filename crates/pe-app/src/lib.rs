//! pe-app (WS-app, @engine-architect): the application. It spawns the threads, connects their queues and orders
//! startup and shutdown; each crate keeps its own loop logic (docs/spec/app.md).
//!
//! - [`clock`]: the one host clock every thread shares, and the frame clock of a world run alone.
//! - [`net`]: the network side: the endpoint, the M1 interim's open and join, and the simulation's `NetHook`.
//! - [`genesis`]: the genesis record: what the opener builds frame 0 from (alone, or the M1 interim's two members),
//!   and its checks.
//! - [`join`]: joining from a cut: pe-app's join messages and the inviter's side of a join.
//! - [`sim`]: the simulation thread: one tick (app.md 3), its wait, the replica's budget, start and stop.
//! - [`phases`]: where the simulation thread's time goes, step by step, to find what slows a machine.
//! - [`replay`]: `--check-replay`, the opener's replay of its session from frame 0 against every final cut's root.
//! - [`standin`]: an agreement and a replica that stand in until pe-agree and pe-replica's replica land.
//! - [`vr`]: VR mode's frame sink, which draws the newest view into pe-xr's swapchain images.
//! - [`fault`]: `--inject-fault-at`, a deliberate test fault on this machine only (M1 demo step 7), and the world
//!   every replica is over.
//! - [`world`]: the world a machine opens, under pe-replica's replica: for now a new, empty one.
//!
//! The binary (`src/main.rs`) runs a world alone on the desktop. The network, VR, MCP, configuration and invites join
//! as their crates land.

pub mod address;
#[cfg(test)]
mod agent_demo;
pub mod agents;
#[cfg(test)]
mod all_there;
pub mod ambience;
pub mod api;
pub mod archive;
pub mod arriving;
pub mod artifact;
pub mod asked_before;
pub mod asking;
pub mod blobs;
pub mod browse;
/// (Q6 slice 3b) Browsing a domain without joining it: the requesting side.
pub mod browsing;
pub mod builds;
pub mod capture;
pub mod cells_told;
pub mod click;
pub mod clip;
pub mod clock;
pub mod clocks;
pub mod coalesce;
pub mod console;
pub mod cutlog;
pub mod cycles;
pub mod dash_pose;
pub mod desync;
pub mod desync_choice;
pub mod diverge;
pub mod domains;
pub mod entering;
pub mod exchange;
pub mod fault;
pub mod files;
pub mod folders;
pub mod fps;
pub mod friends;
pub mod gave;
pub mod genesis;
pub mod gov_desk;
pub mod handfeel;
pub mod held;
pub mod hidden;
pub mod home;
pub mod image;
pub mod index;
pub mod invite;
#[cfg(test)]
mod isolation;
pub mod join;
pub mod joining;
pub mod kick;
pub mod kin_page;
pub mod lag;
pub mod last_admin;
pub mod late_actions;
pub mod launch;
pub mod leap;
pub mod leave;
pub mod left_apart;
pub mod left_out;
pub mod local;
pub mod local_scripts;
pub mod log;
pub mod log_notes;
pub mod look;
pub mod looked;
pub mod lost_edits;
pub mod may;
pub mod media;
pub mod mediaui;
pub mod mending;
pub mod menu;
pub mod merging;
pub mod messages;
pub mod movelog;
pub mod mydomain;
pub mod net;
pub mod news;
pub mod order_notes;
mod own_arrival;
mod own_changes;
mod own_fall;
pub mod own_looks;
mod own_presence;
pub mod own_values;
pub mod own_version;
pub mod part_start;
pub mod people_page;
pub mod phases;
pub mod picture;
pub mod player_name;
pub mod player_shaders;
pub mod put_back;
pub mod raise;
pub mod recent;
pub mod replay;
pub mod resimview;
#[cfg(test)]
mod resolve_cost;
pub mod responding;
pub mod returning;
pub mod role_news;
pub mod roles_page;
pub mod router;
pub mod script_list;
pub mod scripted;
pub mod scripts;
pub mod scripts_page;
pub mod serve;
pub mod session;
pub mod sessions_page;
pub mod settings;
pub mod settling;
pub mod shader_trial;
pub mod shipped;
pub mod shown;
pub mod sim;
pub mod slow;
pub mod slowframe;
#[cfg(test)]
mod sources;
pub mod spawn;
pub mod split;
pub mod stall;
pub mod stamp;
pub mod standin;
pub mod standing;
pub mod standstill;
pub mod starting;
pub mod storing;
pub mod talk_page;
pub mod textfield;
pub mod their_world;
pub mod through;
pub mod tower;
pub mod trace;
pub mod traffic;
pub mod undecided;
pub mod unlinked;
pub mod vr;
pub mod waking;
pub mod walking;
pub mod way;
pub mod way_out;
#[cfg(test)]
mod witness;
pub mod world;

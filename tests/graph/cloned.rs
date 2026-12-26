//! The same tests with clones of what the queries return. The lists are in other memory then, which does not tell
//! which copy of a row the context is given.

#![allow(clippy::duplicate_mod)]

use super::*;

const CLONES: bool = true;

#[macro_use]
#[path = "changes.rs"]
mod changes;
#[path = "loading.rs"]
mod loading;
#[path = "orphans.rs"]
mod orphans;

//! The apps this binary is built with. The kernel iterates `APPS` at the five places named in
//! `crate::app`, and names no app itself.

use crate::app::App;

pub static APPS: &[&dyn App] = &[];

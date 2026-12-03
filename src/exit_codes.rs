#![allow(dead_code)]
pub const SUCCESS: i32 = 0;
pub const GENERAL_ERROR: i32 = 1;
pub const USAGE_ERROR: i32 = 2;
pub const REFUSED: i32 = 3;
pub const PERMISSION_ERROR: i32 = 4;
pub const NOT_FOUND: i32 = 5;
/// Overwrite failed or stopped part-way; the file was not unlinked.
pub const INCOMPLETE: i32 = 6;
pub const INTERRUPTED: i32 = 130;

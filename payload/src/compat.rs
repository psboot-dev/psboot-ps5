//! What boot files and loaders from before need. Each says when it can go.
use ps5_platform::cmdline;

/// `key=value` for this start also as `ps5boot.<key>`, the only spelling a stage-1 from before psboot reads.
/// Goes when no boot files from before the psboot.<key> rename is in use.
pub fn stage1_args(key: &str, value: &str) -> [String; 2] {
    [cmdline::old(key, value), format!("{key}={value}")]
}

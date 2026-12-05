pub mod credentials;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod http;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod locks;
pub mod paths;
pub(crate) mod private_fs;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod transaction;
pub mod usage;
pub(crate) mod refresh;
pub(crate) mod sessions;
pub(crate) mod accounts;
pub(crate) mod login;
pub(crate) mod poller;
pub(crate) mod credits;
pub(crate) mod grant_binding;

pub(crate) fn now() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) }

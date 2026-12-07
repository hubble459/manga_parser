use http_cache_reqwest::{CACacheManager, Cache, CacheMode, HttpCache, HttpCacheOptions};
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware, RequestBuilder};
use reqwest_retry::{policies::ExponentialBackoff, RetryTransientMiddleware};

#[macro_use]
extern crate log;

pub use reqwest::Url;

mod dead_host_guard;
pub mod config;
pub mod error;
pub mod model;
pub mod scraper;
pub mod util;

// Not a browser UA: Cloudflare (e.g. on ezmanga) blocks clients that claim to be Chrome but don't connect like it.
// A config can set its own `user_agent` for its hostnames.
pub(crate) const DEFAULT_USER_AGENT: &str = concat!("manga_parser/", env!("CARGO_PKG_VERSION"));

lazy_static::lazy_static! {
    /// Hostname -> each config's `user_agent`.
    pub(crate) static ref USER_AGENTS: std::sync::RwLock<std::collections::HashMap<String, String>> = Default::default();

    /// The client's cookie store, seeded with each config's `cookies`.
    pub static ref COOKIE_JAR: std::sync::Arc<reqwest::cookie::Jar> = Default::default();

    pub static ref HTTP_CLIENT: ClientWithMiddleware = {
        // Retry up to 3 times with increasing intervals between attempts.
        let retry_policy = ExponentialBackoff::builder()
            .build_with_max_retries(3);
        ClientBuilder::new(
            reqwest::ClientBuilder::default()
                .cookie_provider(COOKIE_JAR.clone())
                // Fail fast on unreachable hosts; requests set their own overall timeout.
                .connect_timeout(std::time::Duration::from_secs(5))
                .build()
                .unwrap()
        )
            .with(Cache(HttpCache {
                mode: CacheMode::ForceCache,
                manager: CACacheManager::new("http-cacache".into(), true),
                options: HttpCacheOptions::default(),
            }))
            // Between the cache and the retry policy: a cache hit still serves instantly
            // regardless of a host's dead-mark, and a host is only marked dead once the
            // retry policy has genuinely exhausted its attempts, not on a single flaky one.
            .with(dead_host_guard::DeadHostGuard)
            .with(RetryTransientMiddleware::new_with_policy(retry_policy))
            .with_init(|request: RequestBuilder| -> RequestBuilder {
                request.header(reqwest::header::ACCEPT, "*/*")
            })
            .build()
    };
}

// #[cfg(test)]
// mod tests {
//     use std::path::Path;
//     use std::time::Duration;

//     use crate::{core::config::ConfigWatcher, CONFIGS};

//     #[test]
//     fn load_configs() -> Result<(), Box<dyn std::error::Error>> {
//         let config_dir = Path::new("configs");
//         let mut config_watcher = ConfigWatcher::new(config_dir.to_path_buf());

//         // Load initial configurations
//         config_watcher.load_configs()?;

//         // Create a channel for communication between threads
//         let (tx, rx) = std::sync::mpsc::channel();

//         // Spawn a thread to run the directory watcher
//         std::thread::spawn(move || {
//             config_watcher
//                 .watch_config_dir(tx, rx)
//                 .expect("Watcher error");
//         });

//         let manga = crate::core::scraper::scrape_manga(
//             "https://isekaiscan.top/manga/god-of-martial-arts",
//             include_str!("../tests/fragments/madara.html"),
//         );
//         println!("manga: {:#?}", manga);

//         loop {
//             std::thread::sleep(Duration::from_secs(2));

//             let configs = CONFIGS.lock().unwrap();
//             for (_path, _config) in configs.iter() {
//                 // println!("{path}: {:#?}", config.clone().try_deserialize::<MangaConfig>());
//             }
//         }
//     }
// }

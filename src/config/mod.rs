use serde::Deserialize;

use self::{accept::Accept, manga::Manga, search::SearchConfig, images::Images};

pub mod accept;
pub mod array_selector;
pub mod array_selector_options;
pub mod chapter;
pub mod manga;
pub mod search;
pub mod images;
pub mod string_selector;
pub mod string_selector_options;

#[cfg_attr(feature = "debug", derive(Debug))]
#[derive(Deserialize)]
pub struct MangaScraperConfig {
    pub name: String,
    pub accept: Accept,
    pub manga: Manga,
    pub images: Images,
    #[serde(default)]
    pub search: Vec<SearchConfig>,
    pub date_formats: Vec<String>,
    /// An adult-only site: every manga scraped with this config is marked `nsfw`.
    #[serde(default)]
    pub nsfw: bool,
    /// `name=value` cookies sent to every hostname in `accept.hostnames`,
    /// e.g. a site's "I'm an adult" confirmation.
    #[serde(default)]
    pub cookies: Vec<String>,
    /// User-Agent sent to every hostname in `accept.hostnames`, instead of
    /// the default `manga_parser/<version>`.
    #[serde(default)]
    pub user_agent: Option<String>,
}

#[cfg(test)]
mod test {
    use std::path::Path;

    use config::{builder::DefaultState, ConfigBuilder, File};

    #[test]
    fn test_selector_deserialization() {
        let manga_scraper_config = ConfigBuilder::<DefaultState>::default()
            .add_source(File::from(Path::new("configs/madara.yaml")))
            .build()
            .unwrap()
            .try_deserialize::<super::MangaScraperConfig>()
            .unwrap();

        println!("{:#?}", manga_scraper_config);
    }
}

use std::{collections::HashMap, time::Duration};

use chrono::{DateTime, Utc};
use config::{builder::DefaultState, ConfigBuilder, File, FileFormat};
use convert_case::Casing;
use include_dir::{include_dir, Dir};
use kuchiki::{traits::TendrilSink, NodeRef};
use http_cache_reqwest::CacheMode;
use reqwest::{Method, StatusCode, Url};

use crate::{
    config::{
        array_selector::ArraySelectors,
        chapter::{EmbeddedJson, EmbeddedJsonFormat, EmbeddedUnpack, FetchExternal},
        search::SearchBodyFormat,
        string_selector::StringSelectors,
        string_selector_options::{self, StringSelection},
        MangaScraperConfig,
    },
    error::ScrapeError,
    model::{Chapter, Manga, MangaBuilder, SearchManga},
    util::kuchiki_elements::ElementsTrait,
    HTTP_CLIENT,
};

use super::MangaScraper;

// Embedded at compile time rather than read from a runtime "configs" directory - that
// used to mean every consumer (rumgap, prior ad-hoc server copies) needed its own vendored
// copy of these files, which drifted from this one silently. Now there's exactly one place
// the bytes live, and any consumer gets them for free just by depending on this crate.
static CONFIGS_DIR: Dir = include_dir!("$CARGO_MANIFEST_DIR/configs");

pub struct GenericScraper {
    configs: Vec<MangaScraperConfig>,
}

impl GenericScraper {
    pub fn new() -> Result<Self, ScrapeError> {
        let mut configs = vec![];

        for file in CONFIGS_DIR.files() {
            if matches!(
                file.path().extension().unwrap_or_default().to_str().unwrap(),
                "yaml" | "yml"
            ) {
                let contents = file
                    .contents_utf8()
                    .expect("embedded scraper config is valid UTF-8");
                let config = ConfigBuilder::<DefaultState>::default()
                    .add_source(File::from_str(contents, FileFormat::Yaml))
                    .build()?;
                let manga_config = config.try_deserialize::<MangaScraperConfig>()?;
                seed_cookies(&manga_config);
                seed_user_agent(&manga_config);

                configs.push(manga_config);
            }
        }
        Ok(Self { configs })
    }

    pub fn configs(&self) -> &[MangaScraperConfig] {
        &self.configs
    }

    fn select_required_url(
        &self,
        url: &Url,
        selector: &StringSelectors,
        doc: NodeRef,
    ) -> Result<reqwest::Url, ScrapeError> {
        self.select_url(url, selector, doc)?
            .ok_or(ScrapeError::WebScrapingError(format!(
                "Missing required url with selectors: {:?}",
                selector.selectors
            )))
    }

    fn select_url(
        &self,
        url: &Url,
        selector: &StringSelectors,
        doc: NodeRef,
    ) -> Result<Option<reqwest::Url>, ScrapeError> {
        let url_string = self.select_string(selector, doc)?;
        if let Some(url_string) = url_string {
            Ok(Some(
                url.join(&url_string)
                    .map_err(|e| ScrapeError::NotAValidURL(e.to_string()))?,
            ))
        } else {
            Ok(None)
        }
    }

    fn select_required_string(&self, selector: &StringSelectors, doc: NodeRef) -> Result<String, ScrapeError> {
        self.select_string(selector, doc)?
            .ok_or(ScrapeError::WebScrapingError(format!(
                "Missing required field with selectors: {:?}",
                selector.selectors
            )))
    }

    fn select_string(&self, selectors: &StringSelectors, doc: NodeRef) -> Result<Option<String>, ScrapeError> {
        for selector in &selectors.selectors {
            let elements = doc
                .select(&selector.selector)
                .map_err(|_| ScrapeError::SelectorError(selector.selector.clone()))?;

            let mut text = match &selector.options.text_selection {
                StringSelection::AllText { join_with } => elements.all_text(join_with),
                StringSelection::OwnText => elements.own_text(),
                StringSelection::Attributes(attrs) => {
                    let first_attr = elements.attr_first_of(attrs).unwrap_or_default();
                    first_attr
                }
            };

            // Trim text
            text = text.trim().to_string();
            if !text.is_empty() {
                // Cleanup the text
                for cleanup in &selector.options.cleanup {
                    text = cleanup
                        .replace_regex
                        .replace_all(&text, &cleanup.replace_with)
                        .to_string();
                }
                // Fix capitalization
                text = match &selector.options.fix_capitalization {
                    string_selector_options::FixCapitalization::Title => text.to_case(convert_case::Case::Title),
                    string_selector_options::FixCapitalization::Skip => text,
                };

                if !text.is_empty() {
                    return Ok(Some(text));
                } else {
                    return Ok(None);
                }
            }
        }
        Ok(None)
    }

    fn select_string_array(&self, selectors: &ArraySelectors, doc: NodeRef) -> Result<Vec<String>, ScrapeError> {
        for selector in &selectors.selectors {
            let elements = doc
                .select(&selector.selector)
                .map_err(|_| ScrapeError::SelectorError(selector.selector.clone()))?;

            let mut items = vec![];

            for element in elements {
                let element = element.as_node();

                let mut text = match &selector.options.text_selection {
                    StringSelection::AllText { join_with } => element.all_text(join_with),
                    StringSelection::OwnText => element.own_text(),
                    StringSelection::Attributes(attrs) => element.attr_first_of(attrs).unwrap_or_default(),
                };
                // Trim text
                text = text.trim().to_string();
                // Cleanup the text
                for cleanup in &selector.options.cleanup {
                    text = cleanup
                        .replace_regex
                        .replace_all(&text, &cleanup.replace_with)
                        .to_string();
                }
                // Fix capitalization
                text = match &selector.options.fix_capitalization {
                    string_selector_options::FixCapitalization::Title => text.to_case(convert_case::Case::Title),
                    string_selector_options::FixCapitalization::Skip => text,
                };
                if !text.is_empty() {
                    // Split text
                    if let Some(split_regex) = &selector.options.text_split_regex {
                        let mut parts = split_regex.split(&text).map(String::from).collect();
                        debug!("Split {text} with {:?}: {:#?}", split_regex, parts);
                        items.append(&mut parts);
                    } else {
                        items.push(text);
                    }
                }
            }

            if selector.options.unique {
                let mut seen = std::collections::HashSet::new();
                items.retain(|item| seen.insert(item.clone()));
            }
            if !items.is_empty() {
                return Ok(items);
            }
        }

        Ok(vec![])
    }

    async fn do_search(
        &self,
        config: &MangaScraperConfig,
        hostname: &str,
        query: &str,
    ) -> Result<Vec<SearchManga>, ScrapeError> {
        let search_config = &config.search;
        let search_config = search_config
            .iter()
            .find(|search| search.hostnames.contains(&hostname.to_string()));

        if search_config.is_none() {
            return Err(ScrapeError::SearchNotSupported(vec![hostname.to_string()]));
        }
        let search_config = search_config.unwrap();

        let mut query = query.to_string();
        debug!("[SEARCH]: Searching for {query} on {hostname}");
        for format in &search_config.query_format {
            query = format
                .replace_regex
                .replace_all(&query, &format.replace_with)
                .to_string();
        }

        let mut search_url = search_config
            .search_url
            .replace("{hostname}", hostname)
            .replace("{query}", &query);
        if !search_url.starts_with("http") {
            search_url = String::from("https://") + &search_url;
        }
        let search_url = Url::parse(&search_url).map_err(|e| ScrapeError::NotAValidURL(e.to_string()))?;
        debug!("[SEARCH]: Search URL is {}", search_url.to_string());

        let method = match search_config.method.as_str() {
            "post" => Method::POST,
            _ => Method::GET,
        };
        let body = search_config.body.as_ref().map(|body| match search_config.body_format {
            SearchBodyFormat::Form => RequestBody {
                content_type: "application/x-www-form-urlencoded; charset=UTF-8",
                data: body.replace("{query}", &query),
            },
            SearchBodyFormat::Json => {
                // A JSON string's contents, so quotes in the query can't break the body.
                let escaped = serde_json::to_string(&query).unwrap_or_default();
                RequestBody {
                    content_type: "application/json",
                    data: body.replace("{query}", &escaped[1..escaped.len() - 1]),
                }
            }
        });

        let doc = if let Some(json_array) = &search_config.json_array {
            let (json, ..) = fetch_json_config(&search_url, method, body).await?;
            let html = crate::util::json::flatten_json_array_to_html(
                &json,
                json_array,
                search_config.json_url_template.as_deref(),
                hostname,
                search_url.as_str(),
            )?;
            html_to_doc(&html)?
        } else {
            let (doc, ..) = fetch_doc_config(&search_url, method, body).await?;
            doc
        };

        let elements = {
            let mut elements: Option<kuchiki::iter::Select<kuchiki::iter::Elements<kuchiki::iter::Descendants>>> = None;
            for selector in &search_config.selectors.base.selectors {
                elements = Some(
                    doc.select(&selector.selector)
                        .map_err(|_| ScrapeError::SelectorError("Error in search base selector".to_string()))?,
                );
                if elements.as_ref().is_some_and(|els| !els.is_empty()) {
                    break;
                }
            }
            elements.ok_or(ScrapeError::SelectorError("Error in search base selector".to_string()))
        }?;

        let mut search_results = vec![];

        for element in elements {
            search_results.push(SearchManga {
                url: self.select_required_url(&search_url, &search_config.selectors.url, element.as_node().clone())?,
                title: self.select_required_string(&search_config.selectors.title, element.as_node().clone())?,
                cover_url: search_config
                    .selectors
                    .cover_url
                    .as_ref()
                    .and_then(|selector| self.select_url(&search_url, selector, element.as_node().clone()).ok())
                    .flatten(),
                posted: search_config
                    .selectors
                    .posted
                    .as_ref()
                    .and_then(|selector| {
                        self.select_date(&config.date_formats, selector, element.as_node().clone())
                            .ok()
                    })
                    .flatten(),
            })
        }

        Ok(search_results)
    }

    async fn fetch_external(
        &self,
        url: &Url,
        mut doc: NodeRef,
        fetch_external: &[FetchExternal],
    ) -> Result<NodeRef, ScrapeError> {
        for ext_fetch in fetch_external {
            let hostname = url.host_str().unwrap();
            debug!(
                "[external] Trying fetch on {} with selectors ({:#?})",
                hostname, ext_fetch.id.selectors
            );
            let element = self.select_string(&ext_fetch.id, doc.clone()).ok();
            if let Some(Some(text)) = element {
                debug!("[external] Found {:?}", text);
                let id = ext_fetch.regex.captures(&text);
                if let Some(id) = id.and_then(|id| id.name("id")) {
                    let id = id.as_str();
                    debug!("[external] Which is id {}", id);
                    let chapter_url = ext_fetch.url.replace("{id}", id);
                    let chapter_url = chapter_url.replace("{host}", hostname);
                    let chapter_url = chapter_url.replace("{url}", url.as_str());
                    debug!("[external] URL is {}", chapter_url);
                    if let Ok(chapter_url) = url.join(&chapter_url) {
                        debug!("[external] Full URL is {}", chapter_url);
                        let method = match ext_fetch.method.as_str() {
                            "post" => Method::POST,
                            _ => Method::GET,
                        };
                        doc = if let Some(json_array) = &ext_fetch.json_array {
                            let json = fetch_json_pages(&chapter_url, method, json_array, ext_fetch).await?;
                            let html = crate::util::json::flatten_json_array_to_html(
                                &json,
                                "",
                                ext_fetch
                                    .json_url_template
                                    .as_ref()
                                    .map(|template| template.replace("{id}", id))
                                    .as_deref(),
                                hostname,
                                url.as_str(),
                            )?;
                            html_to_doc(&html)?
                        } else {
                            let (chapter_doc, ..) = fetch_doc_config(&chapter_url, method, None).await?;
                            chapter_doc
                        };
                        break;
                    }
                }
            }
        }
        Ok(doc)
    }

    // Generic parse functions
    async fn chapters(
        &self,
        url: &Url,
        config: &MangaScraperConfig,
        doc: NodeRef,
    ) -> Result<Vec<Chapter>, ScrapeError> {
        let chapter_config = &config.manga.chapter;

        let doc = self.fetch_external(url, doc, &chapter_config.fetch_external).await?;
        let doc = match &chapter_config.embedded_json {
            Some(embedded) => embedded_json_doc(url, &doc, embedded)?,
            None => doc,
        };

        let elements = {
            let mut elements = None;
            for selector in &chapter_config.base.selectors {
                elements = Some(
                    doc.select(&selector.selector)
                        .map_err(|_| ScrapeError::SelectorError("Error in chapter base selector".to_string()))?,
                );
                if elements.as_ref().is_some_and(|els| !els.is_empty()) {
                    break;
                }
            }
            elements.ok_or(ScrapeError::SelectorError("Error in chapter base selector".to_string()))
        }?;

        let mut chapters = vec![];
        let total_chapters = elements.len();
        for (index, element) in elements.enumerate() {
            let title = self.select_required_string(&chapter_config.title, element.as_node().clone())?;
            let number_text = chapter_config
                .number
                .as_ref()
                .and_then(|selector| self.select_string(selector, element.as_node().clone()).ok().flatten())
                .unwrap_or_else(|| title.clone());

            chapters.push(Chapter {
                url: self.select_required_url(url, &chapter_config.url, element.as_node().clone())?,
                title,
                number: crate::util::number::try_parse_number(&number_text).unwrap_or((total_chapters - index) as f32),
                date: chapter_config
                    .date
                    .as_ref()
                    .and_then(|selector| {
                        self.select_date(&config.date_formats, selector, element.as_node().clone())
                            .ok()
                    })
                    .flatten(),
            })
        }

        Ok(chapters)
    }

    fn select_date(
        &self,
        date_formats: &[String],
        selector: &StringSelectors,
        doc: NodeRef,
    ) -> Result<Option<DateTime<Utc>>, ScrapeError> {
        let text = self.select_required_string(selector, doc)?;
        Ok(crate::util::date::try_parse_date(&text, date_formats))
    }

    async fn images(&self, url: Url, config: &MangaScraperConfig, doc: NodeRef) -> Result<Vec<Url>, ScrapeError> {
        debug!("[images] parsing images for {}", url.as_str());

        let doc = self.fetch_external(&url, doc, &config.images.fetch_external).await?;
        let doc = match &config.images.embedded_json {
            Some(embedded) => embedded_json_doc(&url, &doc, embedded)?,
            None => doc,
        };

        let page_urls = match &config.images.pages {
            Some(pages) => {
                let mut page_urls: Vec<Url> = vec![];
                for page in self.select_string_array(pages, doc.clone())? {
                    let page_url = url.join(&page).map_err(|e| ScrapeError::NotAValidURL(e.to_string()))?;
                    if !page_urls.contains(&page_url) {
                        page_urls.push(page_url);
                    }
                }
                page_urls
            }
            None => vec![],
        };

        let images = if page_urls.is_empty() {
            self.select_string_array(&config.images.image_selector, doc)?
                .into_iter()
                .map(|image| url.join(&image).map_err(|e| ScrapeError::NotAValidURL(e.to_string())))
                .collect::<Result<Vec<Url>, ScrapeError>>()?
        } else {
            debug!("[images] fetching {} reader pages", page_urls.len());
            let pages = futures::future::try_join_all(page_urls.into_iter().map(|page_url| async move {
                let (page_doc, page_url) = fetch_doc(&page_url).await?;
                self.select_string_array(&config.images.image_selector, page_doc)?
                    .into_iter()
                    .map(|image| page_url.join(&image).map_err(|e| ScrapeError::NotAValidURL(e.to_string())))
                    .collect::<Result<Vec<Url>, ScrapeError>>()
            }))
            .await?;
            pages.into_iter().flatten().collect()
        };
        debug!("[images] parsed {} images to URLs", images.len());

        Ok(images)
    }

    async fn full_manga<'a>(
        &self,
        url: Url,
        config: &MangaScraperConfig,
        doc: NodeRef,
        manga_builder: &'a mut MangaBuilder,
    ) -> Result<&'a mut MangaBuilder, ScrapeError> {
        debug!("[manga] parsing manga at {}", url.as_str());

        // Overwriting URL
        manga_builder.url(url.clone());
        // Status
        if !manga_builder.has_status() {
            if let Some(status) = config
                .manga
                .status
                .as_ref()
                .map_or(Ok(None), |selector| self.select_string(selector, doc.clone()))?
            {
                manga_builder.status(status.clone());
                manga_builder.is_ongoing(self.manga_status(Some(status)));
            }
        }
        // Title
        if !manga_builder.has_title() {
            if let Some(title) = self.select_string(&config.manga.title, doc.clone())? {
                manga_builder.title(title);
            }
        }
        // Description
        if !manga_builder.has_description() {
            if let Some(description) = self.select_string(&config.manga.description, doc.clone())? {
                manga_builder.description(description);
            }
        }
        // Cover URL
        if let Some(cover_url) = config
            .manga
            .cover_url
            .as_ref()
            .map_or(Ok(None), |selector| self.select_url(&url, selector, doc.clone()))?
        {
            manga_builder.cover_url(cover_url);
        }
        // Authors
        manga_builder.authors(
            config
                .manga
                .authors
                .as_ref()
                .map_or(Ok(vec![]), |selector| self.select_string_array(selector, doc.clone()))?,
        );
        // Genres
        manga_builder.genres(
            config
                .manga
                .genres
                .as_ref()
                .map_or(Ok(vec![]), |selector| self.select_string_array(selector, doc.clone()))?,
        );
        // Alternative Titles
        manga_builder.alternative_titles(
            config
                .manga
                .alt_titles
                .as_ref()
                .map_or(Ok(vec![]), |selector| self.select_string_array(selector, doc.clone()))?,
        );
        // Chapters
        if !manga_builder.has_chapters() {
            manga_builder.chapters(self.chapters(&url, config, doc).await?);
        }

        Ok(manga_builder)
    }

    fn manga_status(&self, status: Option<String>) -> bool {
        if let Some(status) = status {
            matches!(
                status.to_lowercase().as_str(),
                "ongoing" | "on-going" | "updating" | "live"
            )
        } else {
            true
        }
    }

    fn get_search_configs_for_hostname(&self, hostname: &str) -> Vec<&MangaScraperConfig> {
        let mut accepted_configs = vec![];
        for config in self.configs.iter() {
            for search in config.search.iter() {
                if search.hostnames.contains(&hostname.to_string()) {
                    accepted_configs.push(config);
                }
            }
        }
        accepted_configs
    }

    fn get_configs_for_url(&self, url: &Url, doc: NodeRef) -> Vec<&MangaScraperConfig> {
        let hostname = url.host_str().unwrap().to_string();
        let mut accepted_configs = vec![];
        for config in self.configs.iter() {
            if config.accept.hostnames.contains(&hostname) {
                accepted_configs.push(config);
            } else {
                for selector in config.accept.selectors.iter() {
                    if doc.select_first(selector).is_ok() {
                        accepted_configs.push(config);
                        break;
                    }
                }
            }
        }
        if log_enabled!(log::Level::Debug) {
            debug!(
                "[config] found {} config(s) for {}",
                accepted_configs.len(),
                url.as_str()
            );
            debug!(
                "[config] {:?}",
                accepted_configs
                    .iter()
                    .map(|config| config.name.as_str())
                    .collect::<Vec<&str>>()
            );
        }
        accepted_configs
    }
}

#[async_trait::async_trait]
impl MangaScraper for GenericScraper {
    async fn manga(&self, url: &Url) -> Result<Manga, ScrapeError> {
        let (doc, url) = fetch_doc(url).await?;

        let accepted_configs = self.get_configs_for_url(&url, doc.clone());

        let mut errors = HashMap::<String, ScrapeError>::new();
        let mut manga_builder = MangaBuilder::new();
        for config in accepted_configs {
            match self
                .full_manga(url.clone(), config, doc.clone(), &mut manga_builder)
                .await
            {
                Ok(manga_builder) => match manga_builder.nsfw(config.nsfw).build() {
                    Ok(manga) => return Ok(manga),
                    Err(e) => {
                        errors.insert(config.name.clone(), ScrapeError::WebScrapingError(e.to_string()));
                    }
                },
                Err(e) => {
                    errors.insert(config.name.clone(), e);
                }
            };
        }

        if errors.is_empty() {
            let hostname = url.host_str().unwrap().to_string();
            Err(ScrapeError::WebsiteNotSupported(format!(
                "No scrapers found for {hostname}"
            )))
        } else {
            Err(ScrapeError::MultipleScrapingErrors(errors))
        }
    }

    async fn chapter_images(&self, chapter_url: &Url) -> Result<Vec<Url>, ScrapeError> {
        let (mut doc, mut url) = fetch_doc(chapter_url).await?;
        if url != *chapter_url && is_login_page(&url) {
            // The cache keeps the sign-in page under the chapter's url, so check the site
            // itself before calling it locked: early-access chapters become public later.
            let (html, fresh_url) = fetch_text(chapter_url, Method::GET, None, Some(CacheMode::Reload)).await?;
            if fresh_url != *chapter_url && is_login_page(&fresh_url) {
                return Err(ScrapeError::LoginRequired(fresh_url.host_str().unwrap_or_default().to_string()));
            }
            (doc, url) = (html_to_doc(&html)?, fresh_url);
        }
        let accepted_configs = self.get_configs_for_url(&url, doc.clone());

        let mut errors = HashMap::<String, ScrapeError>::new();
        for config in accepted_configs {
            match self.images(url.clone(), config, doc.clone()).await {
                Ok(images) => return Ok(images),
                Err(e) => {
                    errors.insert(config.name.clone(), e);
                }
            };
        }

        if errors.is_empty() {
            let hostname = url.host_str().unwrap().to_string();
            Err(ScrapeError::WebsiteNotSupported(format!(
                "No scrapers found for {hostname}"
            )))
        } else {
            Err(ScrapeError::MultipleScrapingErrors(errors))
        }
    }

    async fn accepts(&self, _url: &Url) -> bool {
        true

        // Proper check is below, but feels like a wasted call
        // Also ignores CloudFlare error if there is one
        /*
        if let Ok((doc, url)) = fetch_doc(url).await {
            let accepted_configs = self.get_configs_for_url(&url, doc.clone());
            return !accepted_configs.is_empty();
        }
        false
        */
    }

    async fn search(&self, query: &str, hostnames: &[String]) -> Result<Vec<SearchManga>, ScrapeError> {
        let mut err = None;
        let mut results = vec![];
        for hostname in hostnames {
            let accepted_configs = self.get_search_configs_for_hostname(hostname);
            for config in accepted_configs {
                match self.do_search(&config, hostname, query).await {
                    Ok(mut search_manga) => results.append(&mut search_manga),
                    Err(e) => err = Some(e),
                };
            }
        }
        if !results.is_empty() {
            return Ok(results);
        }

        Err(err.unwrap_or(ScrapeError::SearchNotSupported(hostnames.to_vec())))
    }

    fn searchable_hostnames(&self) -> Vec<String> {
        let mut hostnames = vec![];
        for config in self.configs.iter() {
            for search in config.search.iter() {
                hostnames.append(&mut search.hostnames.clone());
            }
        }
        hostnames.sort();
        hostnames
    }

    fn nsfw_hostnames(&self) -> Vec<String> {
        self.configs
            .iter()
            .filter(|config| config.nsfw)
            .flat_map(|config| config.accept.hostnames.iter().cloned())
            .collect()
    }

    fn search_accepts(&self, hostname: &str) -> bool {
        self.searchable_hostnames().binary_search(&hostname.to_string()).is_ok()
    }
}

/// Decodes the state `embedded` points at and flattens its array into a
/// synthetic document of `div.json-item` elements (see `EmbeddedJson`).
fn embedded_json_doc(url: &Url, doc: &NodeRef, embedded: &EmbeddedJson) -> Result<NodeRef, ScrapeError> {
    let element = doc
        .select_first(&embedded.selector)
        .map_err(|_| ScrapeError::WebScrapingError(format!("Embedded JSON '{}' not found", embedded.selector)))?;
    let text = element.text_contents();
    let text = match embedded.unpack {
        Some(EmbeddedUnpack::Packer) => crate::util::packer::unpack(&text)?,
        None => text,
    };
    let json = match embedded.format {
        EmbeddedJsonFormat::Json => serde_json::from_str(&text)
            .map_err(|e| ScrapeError::WebScrapingError(format!("Invalid embedded JSON: {e}")))?,
        EmbeddedJsonFormat::Devalue => crate::util::devalue::parse(&text)?,
        EmbeddedJsonFormat::Regex => {
            let regex = embedded.item_regex.as_ref().ok_or_else(|| {
                ScrapeError::WebScrapingError("embedded_json format 'regex' requires item_regex".to_string())
            })?;
            let names: Vec<&str> = regex.capture_names().flatten().collect();
            let items = regex
                .captures_iter(&text)
                .map(|captures| {
                    names
                        .iter()
                        .filter_map(|name| {
                            let value = captures.name(name)?.as_str().to_string();
                            Some((name.to_string(), serde_json::Value::String(value)))
                        })
                        .collect::<serde_json::Map<_, _>>()
                        .into()
                })
                .collect();
            serde_json::Value::Array(items)
        }
    };
    let html = crate::util::json::flatten_json_array_to_html(
        &json,
        &embedded.array,
        embedded.url_template.as_deref(),
        url.host_str().unwrap_or_default(),
        url.as_str(),
    )?;
    html_to_doc(&html)
}

fn html_to_doc(html: &str) -> Result<NodeRef, ScrapeError> {
    let doc = std::panic::catch_unwind(|| kuchiki::parse_html().one(html))
        .map_err(|_e| ScrapeError::WebScrapingError("Could not parse HTML".to_string()))?;
    Ok(doc)
}

/// A request body together with its `Content-Type`.
struct RequestBody {
    content_type: &'static str,
    data: String,
}

async fn fetch_text_config(url: &Url, method: Method, body: Option<RequestBody>) -> Result<(String, Url), ScrapeError> {
    fetch_text(url, method, body, None).await
}

/// `cache_mode` overrides the client's cache mode for this one request.
async fn fetch_text(
    url: &Url,
    method: Method,
    body: Option<RequestBody>,
    cache_mode: Option<CacheMode>,
) -> Result<(String, Url), ScrapeError> {
    let mut request = HTTP_CLIENT
        .request(method, url.clone())
        .header(reqwest::header::USER_AGENT, user_agent_for(url))
        .header("Referer", url.to_string())
        .header("Origin", url.to_string())
        // Covers reading the body too: roliascan's ~900 KB chapter pages,
        // stored by the cache middleware, can take over 5 s on a busy host.
        .timeout(Duration::from_secs(30));
    if let Some(cache_mode) = cache_mode {
        request = request.with_extension(cache_mode);
    }

    if let Some(body) = body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, body.content_type)
            .body(body.data);
    }

    let response = HTTP_CLIENT.execute(request.build()?).await?;

    let response = match response.error_for_status() {
        Ok(response) => response,
        Err(e) => {
            if let Some(StatusCode::FORBIDDEN) = e.status() {
                return Err(ScrapeError::CloudflareIUAM);
            } else {
                return Err(e.into());
            }
        }
    };

    let url = response.url().clone();
    let text = response.text().await?;
    Ok((text, url))
}

async fn fetch_doc_config(url: &Url, method: Method, body: Option<RequestBody>) -> Result<(NodeRef, Url), ScrapeError> {
    let (html, url) = fetch_text_config(url, method, body).await?;
    Ok((html_to_doc(&html)?, url))
}

async fn fetch_json_config(
    url: &Url,
    method: Method,
    body: Option<RequestBody>,
) -> Result<(serde_json::Value, Url), ScrapeError> {
    let (text, url) = fetch_text_config(url, method, body).await?;
    let json = serde_json::from_str(&text)
        .map_err(|e| ScrapeError::WebScrapingError(format!("Failed to parse response as JSON: {e}")))?;
    Ok((json, url))
}

/// Put a config's `cookies` in the client's cookie store for its hostnames.
fn seed_cookies(config: &MangaScraperConfig) {
    for hostname in &config.accept.hostnames {
        let Ok(url) = Url::parse(&format!("https://{hostname}/")) else {
            continue;
        };
        for cookie in &config.cookies {
            crate::COOKIE_JAR.add_cookie_str(cookie, &url);
        }
    }
}

/// Remember a config's `user_agent` for its hostnames.
fn seed_user_agent(config: &MangaScraperConfig) {
    let Some(user_agent) = &config.user_agent else {
        return;
    };
    let mut user_agents = crate::USER_AGENTS.write().unwrap();
    for hostname in &config.accept.hostnames {
        user_agents.insert(hostname.to_lowercase(), user_agent.clone());
    }
}

/// The User-Agent to send to `url`'s host.
fn user_agent_for(url: &Url) -> String {
    url.host_str()
        .and_then(|host| crate::USER_AGENTS.read().unwrap().get(&host.to_lowercase()).cloned())
        .unwrap_or_else(|| crate::DEFAULT_USER_AGENT.to_string())
}

/// Upper bound on pages fetched for one paginated `fetch_external`.
const MAX_JSON_PAGES: usize = 100;

/// Fetch the array at `json_array`, following `ext_fetch.json_pagination`
/// when set, and return every item as one JSON array.
async fn fetch_json_pages(
    url: &Url,
    method: Method,
    json_array: &str,
    ext_fetch: &FetchExternal,
) -> Result<serde_json::Value, ScrapeError> {
    let mut items: Vec<serde_json::Value> = Vec::new();
    let mut page_url = url.clone();
    let mut previous_first: Option<serde_json::Value> = None;
    for page_index in 0.. {
        if page_index == MAX_JSON_PAGES {
            warn!("[external] Stopped after {MAX_JSON_PAGES} pages of {url}; the list may be incomplete");
            break;
        }
        let (json, ..) = fetch_json_config(&page_url, method.clone(), None).await?;
        let page = json.pointer(json_array).and_then(serde_json::Value::as_array).ok_or_else(|| {
            ScrapeError::WebScrapingError(format!("JSON path '{json_array}' not found or not an array"))
        })?;
        // An API that ignores the offset would hand back the same page forever.
        if previous_first.is_some() && page.first() == previous_first.as_ref() {
            warn!("[external] {page_url} repeated the previous page; does the API take the offset?");
            break;
        }
        previous_first = page.first().cloned();
        items.extend(page.iter().cloned());

        let Some(pagination) = &ext_fetch.json_pagination else {
            break;
        };
        let has_more = json.pointer(&pagination.has_more).and_then(serde_json::Value::as_bool);
        if has_more != Some(true) || page.is_empty() {
            break;
        }
        let next = match &pagination.cursor {
            Some(pointer) => match json.pointer(pointer) {
                Some(serde_json::Value::String(cursor)) if !cursor.is_empty() => cursor.clone(),
                Some(serde_json::Value::Number(cursor)) => cursor.to_string(),
                _ => break,
            },
            None => items.len().to_string(),
        };
        page_url = with_query_param(url, &pagination.offset_param, &next);
        debug!("[external] Fetching next page {}", page_url);
    }
    Ok(serde_json::Value::Array(items))
}

/// `url` with query parameter `key` set to `value`, replacing any existing one.
fn with_query_param(url: &Url, key: &str, value: &str) -> Url {
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != key)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let mut url = url.clone();
    url.query_pairs_mut().clear().extend_pairs(pairs).append_pair(key, value);
    url
}

/// Whether a redirect landed on a sign-in page (`/login`, `/account/sign-in`, ...).
fn is_login_page(url: &Url) -> bool {
    url.path_segments().is_some_and(|mut segments| {
        segments.any(|segment| {
            matches!(
                segment.to_lowercase().as_str(),
                "login" | "log-in" | "signin" | "sign-in" | "sign_in"
            )
        })
    })
}

async fn fetch_doc(url: &Url) -> Result<(NodeRef, Url), ScrapeError> {
    fetch_doc_config(url, Method::GET, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_query_param() {
        let url = Url::parse("https://example.com/api/chapters?limit=500&offset=0").unwrap();
        assert_eq!(
            with_query_param(&url, "offset", "500").as_str(),
            "https://example.com/api/chapters?limit=500&offset=500"
        );
        let url = Url::parse("https://example.com/api/chapters").unwrap();
        assert_eq!(with_query_param(&url, "offset", "50").as_str(), "https://example.com/api/chapters?offset=50");
    }

    #[test]
    fn picks_a_configs_user_agent_for_its_hostnames() {
        crate::USER_AGENTS
            .write()
            .unwrap()
            .insert("ua-test.example".to_string(), "custom/1.0".to_string());
        let ua = |url: &str| user_agent_for(&Url::parse(url).unwrap());
        assert_eq!(ua("https://UA-TEST.example/manga/x"), "custom/1.0");
        assert_eq!(ua("https://other.example/manga/x"), crate::DEFAULT_USER_AGENT);
    }

    #[test]
    fn detects_sign_in_pages() {
        let page = |url: &str| is_login_page(&Url::parse(url).unwrap());
        assert!(page("https://asurascans.my/account/sign-in?next=%2Fcontent%2Fx"));
        assert!(page("https://example.com/login"));
        assert!(page("https://example.com/user/SignIn/"));
        assert!(!page("https://example.com/content/login-to-the-dungeon/1"));
        assert!(!page("https://example.com/manga/x/chapter-1"));
    }
}

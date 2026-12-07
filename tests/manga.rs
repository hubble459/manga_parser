use manga_parser::{error::ScrapeError, model::Manga, scraper::scraper_manager::ScraperManager, scraper::MangaScraper};
lazy_static::lazy_static! {
    static ref SCRAPER_MANAGER: ScraperManager = ScraperManager::default();
    /// One runtime for every test: the HTTP client's pooled connections belong to
    /// the runtime that opened them, so a per-test runtime would kill connections
    /// other tests are still reusing ("dispatch task is gone").
    static ref RUNTIME: tokio::runtime::Runtime =
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
}

macro_rules! test_manga_mod {
    ($type:ident, $($(#[$meta:meta])*$hostname:ident: $url:literal $(, ignore = [$($ignore:literal),*])?;)+) => {
        mod $type {
            use manga_parser::scraper::MangaScraper;

            $(
                #[doc = "[`url`]: $url"]
                #[allow(non_snake_case)]
                #[test_log::test]
                $(#[$meta])*
                fn $hostname() -> Result<(), $crate::ScrapeError> {
                    $crate::RUNTIME.block_on(async {
                        let ignored = vec![$($($ignore,)*)?];
                        let url = reqwest::Url::parse($url).unwrap();
                        let manga = $crate::SCRAPER_MANAGER.manga(&url).await?;

                        $crate::assert_manga(manga, &ignored).await;

                        Ok(())
                    })
                }
            )+
        }
    };
}

#[test_log::test]
fn test_dates() {
    let date = manga_parser::util::date::try_parse_date("18 April، 2022", &vec!["%d %B، %Y".to_string()]);
    log::info!("date: {:?}", date);

    let date = manga_parser::util::date::try_parse_date("an hour ago", &vec!["%d %B، %Y".to_string()]);
    log::info!("date: {:?}", date);
}

test_manga_mod! {
    mangadex,
    mangadex: "https://mangadex.org/title/c9c0f16b-7bd3-4da6-bd58-fcb4bd10112f/onnamaou-sama-wa-yuusha-kun-o-taosenai";
}

test_manga_mod! {
    madara,
    #[ignore = "CloudflareIUAM"] manhuaus: "https://manhuaus.com/manga/return-of-immortal-warlord/";
    #[ignore = "CloudflareIUAM"] manhwaclan: "https://manhwaclan.com/manga/becoming-a-cheat-level-skill-thief/";
    #[ignore = "CloudflareIUAM"] manhwatop: "https://manhwatop.com/manga/magic-emperor/";
    lhtranslation: "https://lhtranslation.net/manga/isekai-nonbiri-nouka/";
    mangasushi: "https://mangasushi.org/manga/shokei-sareta-saikyou-no-gunnyou-majutsushi-haisenkoku-no-elf-hime-to-kokka-saikensu-sokoku-yo-jama-suru-no-wa-kattedaga-sono-majutsu-tsukutta-no-ore-na-node-kikanai-ga/";
    #[ignore = "CloudflareIUAM"] manhuafast: "https://manhuafast.com/manga/descending-the-mountain-as-invincible-all-chapters/";
    manhuaplus: "https://manhuaplus.com/manga/demon-magic-emperor01/";
    manhuaplus_video_chapters: "https://manhuaplus.com/manga/martial-peak/";
    manhwafan: "https://www.manhwafan.com/manga/dungeon-reset/", ignore = ["authors"];
    mangaread: "https://www.mangaread.org/manga/nano-machine/";
}

test_manga_mod! {
    mangagoku,
    mangagoku: "https://www.mangagoku.com/manga/skip-and-loafer", ignore = ["alt_titles"];
}

/// mangagoku's (formerly kakamanga) chapter API pages its results (at most 999 per request).
#[test_log::test]
fn mangagoku_follows_chapter_pagination() -> Result<(), ScrapeError> {
    RUNTIME.block_on(async {
        let url = reqwest::Url::parse("https://www.mangagoku.com/manga/one-piece").unwrap();
        let manga = SCRAPER_MANAGER.manga(&url).await?;
        assert!(manga.chapters.len() > 999, "Only {} chapters", manga.chapters.len());
        assert!(manga.chapters.iter().any(|chapter| chapter.number == 1.0), "Missing chapter 1");
        assert!(!manga.authors.is_empty(), "Missing authors");
        for author in &manga.authors {
            assert!(!author.contains(':'), "Author still has its label: {author:?}");
        }
        Ok(())
    })
}

/// roliascan's chapter API pages its results (at most 500 per request).
#[test_log::test]
fn roliascan_follows_chapter_pagination() -> Result<(), ScrapeError> {
    RUNTIME.block_on(async {
        let url = reqwest::Url::parse("https://roliascan.com/manga/martial-peak/").unwrap();
        let manga = SCRAPER_MANAGER.manga(&url).await?;
        assert!(manga.chapters.len() > 500, "Only {} chapters", manga.chapters.len());
        assert!(manga.chapters.iter().any(|chapter| chapter.number == 1.0), "Missing chapter 1");
        Ok(())
    })
}

/// ezmanga's chapter API pages by cursor (at most 100 per request) and
/// lists chapters that still have to be bought, which have no images.
#[test_log::test]
fn ezmanga_follows_chapter_cursor() -> Result<(), ScrapeError> {
    RUNTIME.block_on(async {
        let url = reqwest::Url::parse("https://ezmanga.org/series/my-childhood-friends-are-trying-to-kill-me").unwrap();
        let manga = SCRAPER_MANAGER.manga(&url).await?;
        assert!(manga.chapters.len() > 100, "Only {} chapters", manga.chapters.len());
        assert!(
            manga.chapters.iter().any(|chapter| chapter.number == 1.0),
            "Missing chapter 1"
        );
        for chapter in &manga.chapters {
            let path = chapter.url.path();
            assert!(
                path.starts_with("/series/my-childhood-friends-are-trying-to-kill-me/chapter-"),
                "Unexpected chapter url {path}"
            );
        }
        let newest = manga.chapters.iter().max_by(|a, b| a.number.total_cmp(&b.number)).unwrap();
        let images = SCRAPER_MANAGER.chapter_images(&newest.url).await?;
        assert!(!images.is_empty(), "Newest listed chapter {} has no images", newest.number);
        Ok(())
    })
}

/// asurascans.my only serves chapter images through the reader's resize preset.
#[test_log::test]
fn asurascans_my_chapter_images_load() -> Result<(), ScrapeError> {
    RUNTIME.block_on(async {
        let url =
            reqwest::Url::parse("https://asurascans.my/content/max-level-player/abd5ef00-037d-4299-bc0c-9eb323ff7208")
                .unwrap();
        let images = SCRAPER_MANAGER.chapter_images(&url).await?;
        assert_eq!(images.len(), 25);
        let response = reqwest::get(images[0].clone()).await.unwrap();
        assert!(response.status().is_success(), "{} gave {}", images[0], response.status());
        Ok(())
    })
}

/// Some vortexscans series list the Korean language's names as alt titles.
#[test_log::test]
fn vortexscans_drops_language_alt_titles() -> Result<(), ScrapeError> {
    RUNTIME.block_on(async {
        let url = reqwest::Url::parse("https://vortexscans.org/series/reality-quest-2").unwrap();
        let manga = SCRAPER_MANAGER.manga(&url).await?;
        for title in &manga.alternative_titles {
            assert!(!title.contains("韓國語") && !title.contains("朝鮮語"), "Language as alt title: {title:?}");
        }
        Ok(())
    })
}

/// Some fanfox pages are an adult confirmation page without the isAdult cookie.
#[test_log::test]
fn fanfox_passes_adult_gate() -> Result<(), ScrapeError> {
    RUNTIME.block_on(async {
        let url = reqwest::Url::parse("https://newm.fanfox.net/manga/shokushuhime/").unwrap();
        let manga = SCRAPER_MANAGER.manga(&url).await?;
        assert_eq!(manga.title, "Shokushuhime");
        assert!(!manga.chapters.is_empty(), "Missing chapters");
        Ok(())
    })
}

test_manga_mod! {
    weebcentral,
    weebcentral: "https://weebcentral.com/series/01K8B4TXH0C9WXKXN13NGXM9G1/last-boss-toubatsugo-ni-hajimeru-nishuume-boukensha-life";
}

test_manga_mod! {
    asurascans,
    asurascans: "https://asurascans.com/comics/absolute-regression-53fc8424";
}

test_manga_mod! {
    vortexscans,
    vortexscans: "https://vortexscans.org/series/necromancer-academy";
    vortexscans_slash_separated_alt_titles: "https://vortexscans.org/series/survival-story-of-a-sword-king-in-a-fantasy-world";
}

test_manga_mod! {
    mangareader,
    hentai20: "https://hentai20.io/manga/troublesome-employee-warning-uncensored/", ignore = ["authors", "alt_titles"];
}

test_manga_mod! {
    mangatown,
    mangatown: "https://www.mangatown.com/manga/berserk_of_gluttony/";
}

test_manga_mod! {
    fanfox,
    // The mobile site shows no posted dates or alternative titles.
    fanfox: "https://newm.fanfox.net/manga/spirit_farmer/", ignore = ["chapter_date", "alt_titles"];
}

test_manga_mod! {
    ezmanga,
    ezmanga: "https://ezmanga.org/series/the-kind-intruder";
}

test_manga_mod! {
    roliascan,
    roliascan: "https://roliascan.com/manga/level-up-with-the-gods/";
}

/// Ignored may be
/// - genres
/// - authors
/// - alt_titles
/// - chapter_date
async fn assert_manga(manga: Manga, ignore: &[&'static str]) {
    assert!(!manga.title.is_empty(), "Title is empty");
    assert!(!manga.description.is_empty(), "Description is empty");
    assert_ne!(manga.description, "No description", "Description is empty");
    assert!(manga.is_ongoing, "Manga is not ongoing");
    assert!(manga.url.has_host(), "URL is missing host");
    assert!(
        manga.cover_url.is_some_and(|url| url.has_host()),
        "Manga is missing a cover"
    );
    if !ignore.contains(&"genres") {
        assert!(!manga.genres.is_empty(), "Missing genres");
    }
    if !ignore.contains(&"authors") {
        assert!(!manga.authors.is_empty(), "Missing authors");
    }
    if !ignore.contains(&"alt_titles") {
        assert!(!manga.alternative_titles.is_empty(), "Missing alternative titles");
    }
    assert!(!manga.chapters.is_empty(), "Missing chapters");
    let mut unique_urls = vec![];
    for chapter in manga.chapters.iter() {
        assert!(chapter.url.has_host(), "Chapter url is missing host");
        let url = chapter.url.to_string();
        assert!(!unique_urls.contains(&url), "Duplicate chapter url ({url})");
        unique_urls.push(url);
        if !ignore.contains(&"chapter_date") {
            assert!(
                chapter.date.is_some(),
                "Chapter {} is missing a posted date",
                chapter.number
            );
        }
    }

    let first_chapter = manga.chapters.first().unwrap();
    let images = SCRAPER_MANAGER.chapter_images(&first_chapter.url).await.unwrap();
    assert!(
        !images.is_empty(),
        "No images found in chapter ({})",
        &first_chapter.url
    );

    let hostname = manga.url.host_str().expect("Missing hostname in URL");

    if SCRAPER_MANAGER.search_accepts(hostname) {
        let search_results = SCRAPER_MANAGER.search(&manga.title, &[hostname.to_string()]).await;
        let search_results = search_results.unwrap();

        log::info!("sr: {:?}", search_results);

        assert!(!search_results.is_empty(), "No search results");
        let item = search_results
            .into_iter()
            .find(|item| item.title.to_ascii_lowercase() == manga.title.to_ascii_lowercase());
        assert!(item.is_some(), "Could not find manga in search results");
        let item = item.unwrap();
        assert!(item.url.has_host(), "Search url is missing host");
    }
}

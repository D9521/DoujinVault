use super::*;
use crate::db::{Database, NewBookRecord};
use crate::error::MetadataError;
use crate::metadata::online_fetcher::FetchedMetadata;
use crate::model::{BookFormat, MetadataStatus, TagInput, TagNamespace};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct FakeProvider {
    nh_mode: FakeNhBehavior,
    eh_hit_ids: HashSet<String>,
    nh_calls: AtomicUsize,
    eh_calls: AtomicUsize,
}

enum FakeNhBehavior {
    RateLimited429,
    Forbidden403,
    MatchTitles(HashSet<String>),
}

impl BatchMetadataProvider for FakeProvider {
    fn search_nhentai(
        &self,
        title: &str,
        _artists: &[String],
        local_pages: u32,
        _local_lang: &str,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        self.nh_calls.fetch_add(1, Ordering::AcqRel);
        match &self.nh_mode {
            FakeNhBehavior::RateLimited429 => {
                Err(MetadataError::RateLimited("nhentai HTTP 429".to_string()))
            }
            FakeNhBehavior::Forbidden403 => {
                Err(MetadataError::AuthRejected("nhentai HTTP 403".to_string()))
            }
            FakeNhBehavior::MatchTitles(set) => {
                if set.contains(title) {
                    Ok(vec![FetchedMetadata {
                        title: format!("NH {title}"),
                        title_jp: title.to_string(),
                        page_count: local_pages,
                        cover_url: String::new(),
                        source_url: "https://nhentai.net/g/621923/".to_string(),
                        source_name: "nhentai".to_string(),
                        language_badge: "中".to_string(),
                        confidence: 95,
                        visual_verified: false,
                        tags: vec![TagInput::new(TagNamespace::Female, "sole female")],
                    }])
                } else {
                    Ok(Vec::new())
                }
            }
        }
    }

    fn search_ehentai(
        &self,
        title: &str,
        cover_sha1: &str,
        local_pages: u32,
        _artists: &[String],
        _local_lang: &str,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        self.eh_calls.fetch_add(1, Ordering::AcqRel);
        if self.eh_hit_ids.contains(cover_sha1) {
            Ok(vec![FetchedMetadata {
                title: format!("EH {title}"),
                title_jp: title.to_string(),
                page_count: local_pages,
                cover_url: String::new(),
                source_url: format!("https://e-hentai.org/g/123456/{}/", &cover_sha1[..10]),
                source_name: "E-Hentai".to_string(),
                language_badge: "中".to_string(),
                confidence: 90,
                visual_verified: false,
                tags: vec![TagInput::new(TagNamespace::Language, "chinese")],
            }])
        } else {
            Ok(Vec::new())
        }
    }
}

fn seed_test_books(db: &mut Database, count: usize) -> Vec<UnmatchedBookRow> {
    for i in 1..=count {
        let sha = format!("{i:040x}");
        db.upsert_book(&NewBookRecord {
            file_path: format!(r"C:\Books\book_{i}.cbz"),
            file_format: BookFormat::Cbz,
            file_size: 1024,
            mtime_secs: 100,
            raw_filename: format!("[Circle (Author{i})] 推しの【センシティブな】本{i} [DL版].cbz"),
            title: format!("推しの 本{i}"),
            title_jp: String::new(),
            title_norm: format!("推しの本{i}"),
            page_count: 24,
            cover_sha1: sha,
            thumb_rel_path: String::new(),
            language_badge: String::new(),
            metadata_status: MetadataStatus::Tier0,
            source_url: String::new(),
            tags: Vec::new(),
        })
        .unwrap();
    }
    db.list_unmatched_books().unwrap()
}

#[test]
fn degrades_from_nhentai_429_and_403_to_ehentai_without_aborting_batch() {
    for behavior in [FakeNhBehavior::RateLimited429, FakeNhBehavior::Forbidden403] {
        let mut db = Database::open_in_memory().unwrap();
        let books = seed_test_books(&mut db, 5);
        let mut eh_hits = HashSet::new();
        for b in &books[0..4] {
            eh_hits.insert(b.cover_sha1.clone());
        }

        let is_403 = matches!(behavior, FakeNhBehavior::Forbidden403);
        let provider = FakeProvider {
            nh_mode: behavior,
            eh_hit_ids: eh_hits,
            nh_calls: AtomicUsize::new(0),
            eh_calls: AtomicUsize::new(0),
        };
        let tmp = tempfile::tempdir().unwrap();
        let log_file = tmp.path().join("batch_match.log");

        let summary = run_online_batch_match(
            &mut db,
            &books,
            BatchMode::SmartMultiSource,
            &provider,
            None,
            None,
            Some(&log_file),
            |_| {},
        );

        assert!(
            summary.stop_error.is_none(),
            "batch must NOT abort on nhentai 429/403: {:?}",
            summary.stop_error
        );
        assert_eq!(summary.processed, 5);
        assert_eq!(summary.matched_nhentai, 0);
        assert_eq!(summary.matched_ehentai, 4);
        assert_eq!(summary.not_found, 1);
        assert!(summary.last_error.is_some());
        assert_eq!(provider.nh_calls.load(Ordering::Acquire), 1);
        assert_eq!(provider.eh_calls.load(Ordering::Acquire), 5);

        let b5 = db.get_book_detail(books[4].id).unwrap();
        assert!(!b5.nh_not_found);

        let log_text = std::fs::read_to_string(&log_file).unwrap();
        if is_403 {
            assert!(summary.nh_disabled_reason.is_some());
            assert!(log_text.contains("DEGRADE"));
        } else {
            assert!(log_text.contains("COOLDOWN[NH]"));
        }
        assert!(log_text.contains("MATCH[EH]"));
        assert!(log_text.contains("批量補全結束"));
    }
}

#[test]
fn recovers_intact_inner_brackets_from_raw_filename_for_existing_db_rows() {
    let mut db = Database::open_in_memory().unwrap();
    let books = seed_test_books(&mut db, 2);
    let prof = resolve_book_search_profile(&books[0]);
    assert_eq!(prof.title, "推しの【センシティブな】本1");
    assert!(prof.artists.contains(&"Author1".to_string()));
    assert!(prof.artists.contains(&"Circle".to_string()));

    let mut nh_titles = HashSet::new();
    nh_titles.insert("推しの【センシティブな】本1".to_string());
    let provider = FakeProvider {
        nh_mode: FakeNhBehavior::MatchTitles(nh_titles),
        eh_hit_ids: HashSet::new(),
        nh_calls: AtomicUsize::new(0),
        eh_calls: AtomicUsize::new(0),
    };

    let summary = run_online_batch_match(
        &mut db,
        &books,
        BatchMode::SmartMultiSource,
        &provider,
        None,
        None,
        None,
        |_| {},
    );
    assert_eq!(summary.matched_nhentai, 1);
    assert_eq!(summary.not_found, 1);
    assert!(db.get_book_detail(books[1].id).unwrap().nh_not_found);
}

#[test]
fn batch_honors_cancel_flag_and_supports_ehentai_window_batching() {
    let mut db = Database::open_in_memory().unwrap();
    let books = seed_test_books(&mut db, 6);
    let cancel = AtomicBool::new(true);
    let provider = FakeProvider {
        nh_mode: FakeNhBehavior::Forbidden403,
        eh_hit_ids: books.iter().map(|b| b.cover_sha1.clone()).collect(),
        nh_calls: AtomicUsize::new(0),
        eh_calls: AtomicUsize::new(0),
    };
    let cancelled_sum = run_online_batch_match(
        &mut db,
        &books,
        BatchMode::SmartMultiSource,
        &provider,
        None,
        Some(&cancel),
        None,
        |_| {},
    );
    assert!(cancelled_sum.cancelled);
    assert_eq!(cancelled_sum.processed, 0);
    assert!(cancelled_sum.stop_error.is_none());

    struct WindowProvider {
        window_calls: AtomicUsize,
    }
    impl BatchMetadataProvider for WindowProvider {
        fn search_nhentai(
            &self,
            _title: &str,
            _artists: &[String],
            _local_pages: u32,
            _local_lang: &str,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<FetchedMetadata>, MetadataError> {
            unreachable!("EHentaiOnly mode must never call nhentai")
        }

        fn search_ehentai(
            &self,
            _title: &str,
            _cover_sha1: &str,
            _local_pages: u32,
            _artists: &[String],
            _local_lang: &str,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<FetchedMetadata>, MetadataError> {
            unreachable!("window batching should invoke search_ehentai_window")
        }

        fn supports_ehentai_gdata_batching(&self) -> bool {
            true
        }

        fn search_ehentai_window(
            &self,
            batch: &[(UnmatchedBookRow, ResolvedBookQuery)],
            _cancel: Option<&AtomicBool>,
            _on_book_step: &mut dyn FnMut(usize),
        ) -> Vec<Result<Vec<FetchedMetadata>, MetadataError>> {
            self.window_calls.fetch_add(1, Ordering::AcqRel);
            batch
                .iter()
                .map(|(b, p)| {
                    Ok(vec![FetchedMetadata {
                        title: format!("EH-Window {}", p.title),
                        title_jp: p.title.clone(),
                        page_count: b.page_count,
                        cover_url: String::new(),
                        source_url: format!("https://e-hentai.org/g/{}/a1b2c3d4e5/", b.id),
                        source_name: "E-Hentai".to_string(),
                        language_badge: "中".to_string(),
                        confidence: 92,
                        visual_verified: false,
                        tags: Vec::new(),
                    }])
                })
                .collect()
        }
    }

    let wp = WindowProvider {
        window_calls: AtomicUsize::new(0),
    };
    let sum = run_online_batch_match(
        &mut db,
        &books,
        BatchMode::EHentaiOnly,
        &wp,
        None,
        None,
        None,
        |_| {},
    );
    assert_eq!(sum.processed, 6);
    assert_eq!(sum.matched_ehentai, 6);
    assert_eq!(wp.window_calls.load(Ordering::Acquire), 2);
    assert_eq!(
        sum.format_summary_line(BatchMode::EHentaiOnly),
        "E-Hentai 補全完成（6/6）：成功 6｜查無 0｜失敗 0"
    );
    assert!(!sum.has_warning_or_error());
}

#[test]
fn reads_latest_summary_from_batch_log_and_persists_kv_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("batch_match.log");
    std::fs::write(
        &log_path,
        "[100] === 批量補全開始 | mode=SmartMultiSource | total=10 ===\n\
         [110] === 批量補全結束 | 智能補全完成（10/10）：成功 8（NH 6 / EH 2）｜查無 2｜失敗 0 ===\n\
         [200] === 批量補全開始 | mode=EHentaiOnly | total=2 ===\n\
         [210] === 批量補全結束 | E-Hentai 補全完成（2/2）：成功 1｜查無 1｜失敗 0 ===\n",
    )
    .unwrap();

    let latest = read_last_summary_from_log(&log_path).unwrap();
    assert_eq!(latest, "E-Hentai 補全完成（2/2）：成功 1｜查無 1｜失敗 0");

    let mut db = Database::open_in_memory().unwrap();
    assert_eq!(db.load_kv_setting("last_batch_summary").unwrap(), None);
    db.save_kv_setting("last_batch_summary", &latest).unwrap();
    assert_eq!(
        db.load_kv_setting("last_batch_summary").unwrap().as_deref(),
        Some(latest.as_str())
    );
    db.save_kv_setting("last_batch_summary", "").unwrap();
    assert_eq!(
        db.load_kv_setting("last_batch_summary").unwrap().as_deref(),
        Some("")
    );

    db.upsert_book(&NewBookRecord {
        file_path: r"C:\Books\goma_matched.cbz".to_string(),
        file_format: BookFormat::Cbz,
        file_size: 2048,
        mtime_secs: 200,
        raw_filename: "[黒ごま製造工場 (ごまゴリラ)] 尻穴便女 堕 [中国翻訳].cbz".to_string(),
        title: "Shiriana Benjo da".to_string(),
        title_jp: "[黒ごま製造工場 (ごまゴリラ)] 尻穴便女 堕".to_string(),
        title_norm: "shirianabenjoda".to_string(),
        page_count: 55,
        cover_sha1: String::new(),
        thumb_rel_path: String::new(),
        language_badge: "中".to_string(),
        metadata_status: MetadataStatus::Tier2,
        source_url: "https://nhentai.net/g/539311/".to_string(),
        tags: vec![
            TagInput::new(TagNamespace::Artist, "goma gorilla"),
            TagInput::new(TagNamespace::Group, "kurogoma seizou koujou"),
        ],
    })
    .unwrap();
    let learned = db.learn_artist_aliases().unwrap();
    assert_eq!(
        learned.resolve_romaji_artists(&["ごまゴリラ".to_string()]),
        vec!["goma gorilla".to_string()]
    );
    assert_eq!(
        learned.resolve_romaji_groups(&["黒ごま製造工場".to_string()]),
        vec!["kurogoma seizou koujou".to_string()]
    );
}

#[test]
fn disabling_auto_fallback_ehentai_skips_eh_and_pauses_on_nh_auth_failure() {
    use crate::model::BatchIntervalPreset;

    assert_eq!(BatchIntervalPreset::Conservative.scale_millis(1500), 2250);
    assert_eq!(BatchIntervalPreset::Standard.scale_millis(1500), 1500);
    assert_eq!(BatchIntervalPreset::Fast.scale_millis(1500), 975);

    struct NoEhProvider {
        eh_called: AtomicBool,
        mode_auth_err: bool,
    }
    impl BatchMetadataProvider for NoEhProvider {
        fn search_nhentai(
            &self,
            _title: &str,
            _artists: &[String],
            _local_pages: u32,
            _local_lang: &str,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<FetchedMetadata>, MetadataError> {
            if self.mode_auth_err {
                Err(MetadataError::AuthRejected("HTTP 401".to_string()))
            } else {
                Ok(Vec::new())
            }
        }

        fn search_ehentai(
            &self,
            _title: &str,
            _cover_sha1: &str,
            _local_pages: u32,
            _artists: &[String],
            _local_lang: &str,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<FetchedMetadata>, MetadataError> {
            self.eh_called.store(true, Ordering::Release);
            Ok(Vec::new())
        }
    }

    let mut db = Database::open_in_memory().unwrap();
    let id = db
        .upsert_book(&NewBookRecord {
            file_path: r"C:\Books\no_eh_fallback.cbz".to_string(),
            file_format: BookFormat::Cbz,
            file_size: 1024,
            mtime_secs: 100,
            raw_filename: "Test Book.cbz".to_string(),
            title: "Test Book".to_string(),
            title_jp: String::new(),
            title_norm: "testbook".to_string(),
            page_count: 24,
            cover_sha1: "a".repeat(40),
            thumb_rel_path: String::new(),
            language_badge: "中".to_string(),
            metadata_status: MetadataStatus::Tier0,
            source_url: String::new(),
            tags: Vec::new(),
        })
        .unwrap();
    let books = db.list_unmatched_books().unwrap();

    let p_miss = NoEhProvider {
        eh_called: AtomicBool::new(false),
        mode_auth_err: false,
    };
    let sum_miss = run_online_batch_match_with_options(
        &mut db,
        &books,
        BatchMode::SmartMultiSource,
        BatchRunOptions {
            auto_fallback_ehentai: false,
        },
        &p_miss,
        None,
        None,
        None,
        |_| {},
    );
    assert!(!p_miss.eh_called.load(Ordering::Acquire));
    assert_eq!(sum_miss.not_found, 1);
    assert!(db.get_book_detail(id).unwrap().nh_not_found);

    db.mark_book_nh_not_found(id, false).unwrap();
    let books2 = db.list_unmatched_books().unwrap();
    let p_auth = NoEhProvider {
        eh_called: AtomicBool::new(false),
        mode_auth_err: true,
    };
    let sum_auth = run_online_batch_match_with_options(
        &mut db,
        &books2,
        BatchMode::SmartMultiSource,
        BatchRunOptions {
            auto_fallback_ehentai: false,
        },
        &p_auth,
        None,
        None,
        None,
        |_| {},
    );
    assert!(!p_auth.eh_called.load(Ordering::Acquire));
    assert!(sum_auth.stop_error.is_some());
}

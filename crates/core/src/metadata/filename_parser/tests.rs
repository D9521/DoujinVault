use super::*;

#[test]
fn parses_16_real_world_doujinshi_filenames() {
    let p1 = parse_doujin_filename(
        "(C103) [BlueSky (Aoi Sora)] Summer Memories (Blue Archive) [Chinese] [Uncensored].cbz",
    );
    assert_eq!(p1.event.as_deref(), Some("C103"));
    assert_eq!(p1.group.as_deref(), Some("BlueSky"));
    assert_eq!(p1.artists, vec!["Aoi Sora"]);
    assert_eq!(p1.title, "Summer Memories");
    assert_eq!(p1.parody.as_deref(), Some("Blue Archive"));
    assert_eq!(p1.language_badge, "中");
    assert!(p1.tags.iter().any(|t| t.name == "uncensored"));

    let p2 = parse_doujin_filename(
        "（COMIC1☆22）【夜空社團 (星野光)】星光下的約定（蔚藍檔案）[個人漢化] [無修正] [DL版].cbz",
    );
    assert_eq!(p2.event.as_deref(), Some("COMIC1☆22"));
    assert_eq!(p2.group.as_deref(), Some("夜空社團"));
    assert_eq!(p2.artists, vec!["星野光"]);
    assert_eq!(p2.title, "星光下的約定");
    assert_eq!(p2.parody.as_deref(), Some("蔚藍檔案"));
    assert_eq!(p2.language_badge, "中");
    assert!(p2.tags.iter().any(|t| t.name == "digital"));

    let p3 = parse_doujin_filename(
        "(C102) [DualWorks (Alpha、Beta)] Joint Anthology (Fate Grand Order) [中國翻譯].zip",
    );
    assert_eq!(p3.artists, vec!["Alpha", "Beta"]);
    assert_eq!(p3.parody.as_deref(), Some("Fate Grand Order"));

    let p4 = parse_doujin_filename("[Mizuryu Kei] Pure Love Story [English].cbr");
    assert_eq!(p4.group, None);
    assert_eq!(p4.artists, vec!["Mizuryu Kei"]);
    assert_eq!(p4.title, "Pure Love Story");
    assert_eq!(p4.language_badge, "英");

    let p5 = parse_doujin_filename(
        "(例大祭20) [幻想鄉茶屋 (博麗)] 紅魔館の午後 (東方Project) [生肉].rar",
    );
    assert_eq!(p5.event.as_deref(), Some("例大祭20"));
    assert_eq!(p5.group.as_deref(), Some("幻想鄉茶屋"));
    assert_eq!(p5.artists, vec!["博麗"]);
    assert_eq!(p5.parody.as_deref(), Some("東方Project"));
    assert_eq!(p5.language_badge, "日");

    let p6 = parse_doujin_filename("[ColorLab (Niji)] Rainbow Days [Full Color] [Decensored].cbz");
    assert_eq!(p6.title, "Rainbow Days");
    assert!(p6.tags.iter().any(|t| t.name == "full color"));
    assert!(p6.tags.iter().any(|t| t.name == "uncensored"));

    let p7 = parse_doujin_filename("(C101) [CircleK (Kim)] Midnight Café [Korean].cbz");
    assert_eq!(p7.language_badge, "韓");
    assert_eq!(p7.title, "Midnight Café");

    let p8 = parse_doujin_filename("Original_Sketchbook_2025.pdf");
    assert_eq!(p8.title, "Original_Sketchbook_2025");
    assert!(p8.artists.is_empty());

    let p9 = parse_doujin_filename(
        "(サンクリ2023) [白雪亭 (雪乃)] 冬日戀曲 (原神) [空気系☆漢化] [去碼].cbz",
    );
    assert_eq!(p9.event.as_deref(), Some("サンクリ2023"));
    assert_eq!(p9.parody.as_deref(), Some("原神"));
    assert_eq!(p9.language_badge, "中");

    let p10 = parse_doujin_filename("[Studio X (Ken & Ryu)] Street Tales [Digital].epub");
    assert_eq!(p10.group.as_deref(), Some("Studio X"));
    assert_eq!(p10.artists, vec!["Ken", "Ryu"]);
    assert_eq!(p10.title, "Street Tales");

    let p11 = parse_doujin_filename("(FF42) [台灣社團 (阿明)] 夜市冒險 [中文] [全彩].cbz");
    assert_eq!(p11.event.as_deref(), Some("FF42"));
    assert_eq!(p11.language_badge, "中");
    assert!(p11.tags.iter().any(|t| t.name == "full color"));

    let p12 = parse_doujin_filename("[漢化] 獨立作品標題.cbz");
    assert!(p12.artists.is_empty());
    assert_eq!(p12.language_badge, "中");
    assert_eq!(p12.title, "獨立作品標題");

    let p13 =
        parse_doujin_filename("(C100) [CircleA (AuthorA)] Title Part 2 (Azurlane) [無碼].cbz");
    assert_eq!(p13.title, "Title Part 2");
    assert_eq!(p13.parody.as_deref(), Some("Azurlane"));
    assert!(p13.tags.iter().any(|t| t.name == "uncensored"));

    let p14 = parse_doujin_filename("(紅楼夢18) [紅魔書房 (咲夜)] 紅茶指南 (東方Project).cbz");
    assert_eq!(p14.event.as_deref(), Some("紅楼夢18"));
    assert_eq!(p14.title, "紅茶指南");

    let p15a = parse_doujin_filename("(C103) [Foo (Bar)] Hello, World!! (Parody) [Chinese].cbz");
    let p15b = parse_doujin_filename("[Bar] Ｈｅｌｌｏ　Ｗｏｒｌｄ! [English].zip");
    assert_eq!(p15a.title_norm, p15b.title_norm);
    assert_eq!(p15a.title_norm, "helloworld");

    let opf = EmbeddedMeta {
        title: Some("EPUB 正式書名".to_string()),
        creators: vec!["OPF 作者".to_string()],
        language: Some("zh-TW".to_string()),
        subjects: vec!["schoolgirl uniform".to_string()],
    };
    let p16 = fuse_with_embedded_meta(parse_doujin_filename("book_001.epub"), Some(&opf));
    assert_eq!(p16.title, "EPUB 正式書名");
    assert_eq!(p16.language_badge, "中");
    assert!(p16.artists.contains(&"OPF 作者".to_string()));
    assert!(p16.tags.iter().any(|t| t.name == "schoolgirl uniform"));
}

#[test]
fn preserves_inner_lenticular_brackets_and_parses_leading_scanlation_tags() {
    let p_inner = parse_doujin_filename(
        "[30分5000円ポッキリ (鏡植草)] 推しの【センシティブな】本。 (にじさんじ) [DL版].cbz",
    );
    assert_eq!(p_inner.group.as_deref(), Some("30分5000円ポッキリ"));
    assert_eq!(p_inner.artists, vec!["鏡植草"]);
    assert_eq!(p_inner.title, "推しの【センシティブな】本。");
    assert_eq!(p_inner.parody.as_deref(), Some("にじさんじ"));
    assert!(p_inner.tags.iter().any(|t| t.name == "digital"));
    assert_eq!(
        normalize_title(&p_inner.title),
        normalize_title(
            "[30分5000円ポッキリ (鏡植草)] 推しの【センシティブな】本。 (にじさんじ) [DL版]"
        )
    );

    let p_lead1 = parse_doujin_filename(
        "[臭鼬娘漢化組] (C96) [Bonsketch (ぼんすけ)] くんくんくん [中国翻訳].cbz",
    );
    assert_eq!(p_lead1.event.as_deref(), Some("C96"));
    assert_eq!(p_lead1.group.as_deref(), Some("Bonsketch"));
    assert_eq!(p_lead1.artists, vec!["ぼんすけ"]);
    assert_eq!(p_lead1.title, "くんくんくん");
    assert_eq!(p_lead1.language_badge, "中");

    let p_lead2 = parse_doujin_filename(
        "[臭鼬娘漢化組] [Digital] [Bonsketch (ぼんすけ)] 現れた痴女は年下喰いのスカトロ変態でした 番外編.cbz",
    );
    assert_eq!(p_lead2.group.as_deref(), Some("Bonsketch"));
    assert_eq!(p_lead2.artists, vec!["ぼんすけ"]);
    assert_eq!(
        p_lead2.title,
        "現れた痴女は年下喰いのスカトロ変態でした 番外編"
    );
    assert_eq!(p_lead2.language_badge, "中");
    assert!(p_lead2.tags.iter().any(|t| t.name == "digital"));

    let p_trail = parse_doujin_filename(
        "(C95) [ANIMAL SERVICE (haison)] 三蔵ちゃんと馬(FateGrand Order) 【不咕鸟汉化组】.cbz",
    );
    assert_eq!(p_trail.event.as_deref(), Some("C95"));
    assert_eq!(p_trail.group.as_deref(), Some("ANIMAL SERVICE"));
    assert_eq!(p_trail.artists, vec!["haison"]);
    assert_eq!(p_trail.title, "三蔵ちゃんと馬");
    assert_eq!(p_trail.parody.as_deref(), Some("FateGrand Order"));
    assert_eq!(p_trail.language_badge, "中");

    assert_eq!(normalize_title("星光下的約定"), "星光下的約定");
    assert_eq!(normalize_title("バカ豚"), "バカ豚");

    let p_date = parse_doujin_filename("[2019.02] 孕み神と憑かれた姪 [新桥月白日语社汉化].cbz");
    assert!(p_date.artists.is_empty());
    assert_eq!(p_date.title, "孕み神と憑かれた姪");

    let p_tank = parse_doujin_filename("[むちゃ] (单行本) むちゃBOX [4K掃圖組].cbz");
    assert_eq!(p_tank.artists, vec!["むちゃ"]);
    assert_eq!(p_tank.title, "むちゃBOX");

    let p_mag = parse_doujin_filename(
        "[もんぷち] (COMIC失楽天 2017年05月号) 暇つぶしシましょ！ [MJK-17-Z576] [無邪気漢化組] [無修正].cbz",
    );
    assert_eq!(p_mag.artists, vec!["もんぷち"]);
    assert_eq!(p_mag.title, "暇つぶしシましょ！");
}

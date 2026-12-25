//! 파일명 인코딩 (specs/04 §4.3, §8.4).
//!
//! 추정은 압축 파일 안의 모든 이름을 한 표본으로 보는 단순 베이즈 모델이다. 후보마다 "이 언어의 파일 이름에서
//! 이런 바이트열이 나올 확률"을 구하고, 시스템 언어를 사전 확률로 더해 정규화한다. 짧은 표본에서는
//! 후보 사이의 차이가 저절로 작아지므로 확신도도 낮아진다.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

use encoding_rs::Encoding;
use x_ipc::archive::Candidate;

use crate::names_data as data;

/// 확신한 것으로 보는 기준 (§8.4).
pub const MIN_SCORE: f32 = 0.9;
pub const MIN_GAP: f32 = 0.2;
/// 표본으로 볼 바이트 수의 상한. 10,000개 이름을 20 ms 안에 끝내기 위한 값이다.
const SAMPLE_BYTES: usize = 64 << 10;

/// 자동 추정의 후보 (FR-ARC-021).
pub const CANDIDATES: [&str; 6] = ["cp949", "shift-jis", "gbk", "big5", "cp437", "utf-8"];

/// 디코더. 여섯 후보 외에 인코딩 표준의 모든 이름을 받는다 (FR-ARC-024).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Codec {
    Cp437,
    Std(&'static Encoding),
}

impl Codec {
    pub fn from_name(name: &str) -> Option<Self> {
        let n = name.trim().to_ascii_lowercase();
        Some(match n.as_str() {
            "cp437" | "ibm437" => Self::Cp437,
            "cp949" | "uhc" => Self::Std(encoding_rs::EUC_KR),
            "gbk" | "cp936" => Self::Std(encoding_rs::GBK),
            "cp932" | "shift-jis" => Self::Std(encoding_rs::SHIFT_JIS),
            // 이름에 UTF-16을 쓰는 형식은 백엔드가 이미 풀어서 준다. 바이트 이름에 적용하면 뜻이 없다.
            _ => Encoding::for_label(n.as_bytes())
                .filter(|e| ![encoding_rs::UTF_16LE, encoding_rs::UTF_16BE, encoding_rs::REPLACEMENT].contains(e))
                .map(Self::Std)?,
        })
    }

    /// 설정·결과에 쓰는 이름.
    pub fn id(self) -> String {
        match self {
            Self::Cp437 => "cp437".into(),
            Self::Std(e) if e == encoding_rs::EUC_KR => "cp949".into(),
            Self::Std(e) if e == encoding_rs::SHIFT_JIS => "shift-jis".into(),
            Self::Std(e) => e.name().to_ascii_lowercase(),
        }
    }

    pub fn decode<'a>(self, bytes: &'a [u8]) -> Cow<'a, str> {
        match self {
            Self::Cp437 => cp437(bytes),
            Self::Std(e) => e.decode_without_bom_handling(bytes).0,
        }
    }

    /// 유효하지 않은 바이트열이 있으면 `None`.
    pub fn decode_strict<'a>(self, bytes: &'a [u8]) -> Option<Cow<'a, str>> {
        match self {
            Self::Cp437 => Some(cp437(bytes)),
            Self::Std(e) => e.decode_without_bom_handling_and_without_replacement(bytes),
        }
    }
}

fn cp437(bytes: &[u8]) -> Cow<'_, str> {
    if let Ok(s) = std::str::from_utf8(bytes)
        && s.is_ascii()
    {
        return Cow::Borrowed(s);
    }
    static TABLE: LazyLock<Vec<char>> = LazyLock::new(|| data::CP437.chars().collect());
    bytes.iter().map(|&b| if b < 128 { b as char } else { TABLE[b as usize - 128] }).collect()
}

/// 전체 목록에서 고를 수 있는 인코딩 (여섯 후보 다음에 보인다).
pub const OTHERS: [&str; 22] = [
    "euc-jp",
    "iso-2022-jp",
    "gb18030",
    "windows-1250",
    "windows-1251",
    "windows-1252",
    "windows-1253",
    "windows-1254",
    "windows-1255",
    "windows-1256",
    "windows-1257",
    "windows-1258",
    "windows-874",
    "ibm866",
    "koi8-r",
    "koi8-u",
    "iso-8859-2",
    "iso-8859-5",
    "iso-8859-7",
    "iso-8859-15",
    "macintosh",
    "x-mac-cyrillic",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Guess {
    pub codec: Codec,
    pub confidence: f32,
    pub ambiguous: bool,
    pub ranked: Vec<(Codec, f32)>,
}

type Set = LazyLock<HashSet<char>>;
static HANGUL: Set = LazyLock::new(|| data::HANGUL.chars().collect());
static SIMPLIFIED: Set = LazyLock::new(|| data::SIMPLIFIED.chars().collect());
static TRADITIONAL: Set = LazyLock::new(|| data::TRADITIONAL.chars().collect());
static KANJI: Set = LazyLock::new(|| data::KANJI.chars().collect());

/// 글자 묶음의 확률을 그 묶음의 글자들에 고르게 나눈 값의 로그.
fn share(mass: f64, count: usize) -> f64 {
    (mass / count as f64).ln()
}

/// ASCII 글자 하나의 로그 확률. 모든 후보에 같은 모델을 쓴다.
fn ascii(b: u8) -> f64 {
    match b {
        b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-' | b' ' => share(0.25, 40),
        b'A'..=b'Z' | b'(' | b')' | b'[' | b']' => share(0.04, 30),
        0x20..=0x7e => share(0.01, 25),
        _ => share(1e-7, 33),
    }
}

/// 두 바이트 문자 집합의 이름 하나. 유효하지 않으면 `None`.
fn score_wide(codec: Codec, raw: &[u8], f: impl Fn(char, &[u8]) -> f64) -> Option<f64> {
    let mut sum = 0.0;
    let mut i = 0;
    while i < raw.len() {
        if raw[i] < 0x80 {
            sum += ascii(raw[i]);
            i += 1;
            continue;
        }
        // 한 바이트로 끝나는 글자(반각 가타카나)를 먼저 보고, 아니면 두 바이트를 읽는다.
        let n = if codec == Codec::Std(encoding_rs::SHIFT_JIS) && (0xa1..=0xdf).contains(&raw[i]) { 1 } else { 2 };
        let bytes = raw.get(i..i + n)?;
        let s = codec.decode_strict(bytes)?;
        let mut it = s.chars();
        sum += f(it.next()?, bytes);
        i += n;
    }
    Some(sum)
}

fn korean(c: char, b: &[u8]) -> f64 {
    match c {
        '가'..='힣' if HANGUL.contains(&c) => share(0.85, HANGUL.len()),
        // KS X 1001의 완성형 2,350자
        '가'..='힣' if b[0] >= 0xb0 && b[1] >= 0xa1 => share(0.09, 2000),
        '가'..='힣' => share(0.0005, 8822),
        '\u{e000}'..='\u{f8ff}' => share(1e-9, 100),
        '一'..='鿿' | '\u{f900}'..='\u{faff}' => share(0.004, 4888),
        _ => share(0.01, 900),
    }
}

fn japanese(c: char, b: &[u8]) -> f64 {
    match c {
        'ぁ'..='ゖ' | 'ァ'..='ヶ' | 'ー' | '・' => share(0.5, 175),
        _ if KANJI.contains(&c) => share(0.4, KANJI.len()),
        '\u{ff61}'..='\u{ff9f}' => share(0.003, 63),
        '\u{e000}'..='\u{f8ff}' => share(1e-9, 100),
        // JIS 제1수준
        '一'..='鿿' if b[0] < 0x98 => share(0.06, 2500),
        '一'..='鿿' | '\u{f900}'..='\u{faff}' => share(0.002, 3700),
        _ => share(0.01, 500),
    }
}

fn simplified(c: char, b: &[u8]) -> f64 {
    match c {
        _ if SIMPLIFIED.contains(&c) => share(0.75, SIMPLIFIED.len()),
        // GB 2312 1급 (자주 쓰는 3,755자)
        '一'..='鿿' if (0xb0..=0xd7).contains(&b[0]) && b[1] >= 0xa1 => share(0.17, 3200),
        '一'..='鿿' if b[0] >= 0xd8 && b[1] >= 0xa1 => share(0.004, 3008),
        '一'..='鿿' => share(0.001, 14000),
        '\u{e000}'..='\u{f8ff}' => share(1e-9, 100),
        _ => share(0.01, 800),
    }
}

fn traditional(c: char, b: &[u8]) -> f64 {
    match c {
        _ if TRADITIONAL.contains(&c) => share(0.75, TRADITIONAL.len()),
        // Big5 상용 5,401자
        '一'..='鿿' if (0xa4..=0xc6).contains(&b[0]) => share(0.17, 4800),
        '一'..='鿿' if b[0] >= 0xc9 => share(0.002, 7652),
        '\u{e000}'..='\u{f8ff}' => share(1e-9, 100),
        _ => share(0.008, 800),
    }
}

/// 한 바이트 문자 집합. 로마자 사이의 악센트 글자는 흔하고, 선 문자나 이어지는 특수 글자는 드물다.
fn score_437(raw: &[u8]) -> f64 {
    let mut sum = 0.0;
    for (i, &b) in raw.iter().enumerate() {
        sum += match b {
            0..=0x7f => ascii(b),
            0x80..=0x9a | 0xa0..=0xa5 | 0xe1 => {
                let near = |j: Option<usize>| j.and_then(|j| raw.get(j)).is_some_and(|b| b.is_ascii_alphabetic());
                let hits = near(i.checked_sub(1)) as u8 + near(Some(i + 1)) as u8;
                share([0.0005, 0.05, 0.1][hits as usize], 34)
            }
            0xb0..=0xdf => share(0.0002, 48),
            _ => share(0.001, 40),
        };
    }
    sum
}

fn prior(codec: Codec, locale: &str) -> f64 {
    let l = locale.to_ascii_lowercase().replace('_', "-");
    let hant = l.starts_with("zh") && ["hant", "-tw", "-hk", "-mo"].iter().any(|t| l.contains(t));
    let home = match codec {
        Codec::Std(e) if e == encoding_rs::EUC_KR => l.starts_with("ko"),
        Codec::Std(e) if e == encoding_rs::SHIFT_JIS => l.starts_with("ja"),
        Codec::Std(e) if e == encoding_rs::BIG5 => hant,
        Codec::Std(e) if e == encoding_rs::GBK => l.starts_with("zh") && !hant,
        Codec::Cp437 => !["ko", "ja", "zh"].iter().any(|p| l.starts_with(p)),
        _ => false,
    };
    if home { 5f64.ln() } else { 0.0 }
}

/// 선언되지 않은 이름들의 인코딩을 추정한다 (FR-ARC-021, 022). 선언된 이름은 미리 빼고 넘긴다.
pub fn guess<'a>(names: impl Iterator<Item = &'a [u8]>, locale: &str) -> Guess {
    let utf8 = Codec::Std(encoding_rs::UTF_8);
    let mut seen = HashSet::new();
    let mut sample: Vec<&[u8]> = Vec::new();
    let mut bytes = 0;
    for n in names {
        // 경로의 같은 폴더 이름이 항목 수만큼 되풀이되면 표본이 부풀려지므로 구성 요소마다 한 번만 센다.
        // `\`(0x5c)는 여러 문자 집합에서 둘째 바이트로 쓰이므로 `/`로만 나눈다.
        for part in n.split(|b| *b == b'/') {
            if !part.is_ascii() && bytes < SAMPLE_BYTES && seen.insert(part) {
                bytes += part.len();
                sample.push(part);
            }
        }
    }
    if sample.is_empty() {
        return Guess { codec: utf8, confidence: 1.0, ambiguous: false, ranked: vec![(utf8, 1.0)] };
    }
    let mut scored: Vec<(Codec, f64)> = Vec::new();
    for name in CANDIDATES {
        let codec = Codec::from_name(name).expect("내장 후보");
        let total = match codec {
            Codec::Cp437 => Some(sample.iter().map(|r| score_437(r)).sum()),
            Codec::Std(e) => {
                let one = |r: &&[u8]| -> Option<f64> {
                    if e == encoding_rs::EUC_KR {
                        score_wide(codec, r, korean)
                    } else if e == encoding_rs::SHIFT_JIS {
                        score_wide(codec, r, japanese)
                    } else if e == encoding_rs::GBK {
                        score_wide(codec, r, simplified)
                    } else if e == encoding_rs::BIG5 {
                        score_wide(codec, r, traditional)
                    } else {
                        // 다른 인코딩의 글이 우연히 유효한 UTF-8일 확률은 매우 낮다.
                        let s = std::str::from_utf8(r).ok()?;
                        Some(s.chars().map(|c| if c.is_ascii() { ascii(c as u8) } else { share(0.9, 400) }).sum())
                    }
                };
                sample.iter().map(one).sum::<Option<f64>>()
            }
        };
        if let Some(t) = total {
            // 이웃한 글자는 서로 독립이 아니다. 로그 확률을 줄여 짧은 표본을 과신하지 않게 한다.
            scored.push((codec, t * 0.5 + prior(codec, locale)));
        }
    }
    let top = scored.iter().map(|s| s.1).fold(f64::NEG_INFINITY, f64::max);
    let sum: f64 = scored.iter().map(|s| (s.1 - top).exp()).sum();
    let mut ranked: Vec<(Codec, f32)> = scored.into_iter().map(|(c, s)| (c, ((s - top).exp() / sum) as f32)).collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    // CP437은 언제나 유효하므로 목록이 비지 않는다.
    let (codec, confidence) = ranked[0];
    let gap = confidence - ranked.get(1).map_or(0.0, |r| r.1);
    Guess { codec, confidence, ambiguous: confidence < MIN_SCORE || gap < MIN_GAP, ranked }
}

/// 미리보기에 보일 표본: ASCII가 아닌 글자가 많은 이름부터 (§7).
pub fn sample_names<'a>(names: impl Iterator<Item = &'a [u8]>, count: usize) -> Vec<&'a [u8]> {
    let mut seen = HashSet::new();
    let mut v: Vec<&[u8]> = names
        .filter(|n| !n.is_ascii())
        .map(|n| {
            let n = n.strip_suffix(b"/").unwrap_or(n);
            n.rsplit(|b| *b == b'/').next().unwrap_or(n)
        })
        .filter(|n| !n.is_ascii() && seen.insert(*n))
        .collect();
    v.sort_by_key(|n| std::cmp::Reverse(n.iter().filter(|b| !b.is_ascii()).count()));
    v.truncate(count);
    v
}

pub fn candidates(ranked: &[(Codec, f32)], samples: &[&[u8]]) -> Vec<Candidate> {
    ranked
        .iter()
        .map(|(c, score)| Candidate {
            encoding: c.id(),
            score: *score,
            samples: samples.iter().map(|s| c.decode(s).into_owned()).collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KO: &str = "회의록 보고서 자료 사진 여행 최종 수정본 계약서 견적서 발표자료 이력서 급여명세 일정표 회사소개 제안서 \
        영수증 가족사진 결혼식 졸업논문 강의노트 시험문제 음악 동영상 백업 설치파일 사용설명서 거래처 목록 예산안 세금계산서 \
        부동산 등기부등본 주민등록 초본 신청서 첨부 참고문헌 연구계획 실험결과 디자인 시안 로고 홍보물 포스터 교육과정 \
        학습지도안 생활기록부 출장비 정산 고객명단 재고현황 납품확인서 월간보고 주간업무 인사발령 휴가신청 스크린샷 새폴더";
    const JA: &str = "会議資料 報告書 写真 旅行 最終版 契約書 見積書 発表資料 履歴書 給与明細 予定表 会社案内 提案書 領収書 \
        家族写真 結婚式 卒業論文 講義ノート 試験問題 音楽 動画 バックアップ インストール 取扱説明書 取引先一覧 予算案 請求書 \
        デザイン ロゴ ポスター 教育課程 学習計画 新しいフォルダ スクリーンショット お知らせ あいさつ まとめ メモ 在庫状況 \
        納品書 月次報告 週報 人事異動 休暇届 ドキュメント サンプル テスト データ さくら 東京 大阪出張";
    const ZH: &str = "会议记录 报告 照片 旅行 最终版 合同 报价单 演示文稿 简历 工资单 日程表 公司介绍 提案 发票 家庭照片 婚礼 \
        毕业论文 课堂笔记 考试题目 音乐 视频 备份 安装程序 使用说明 客户名单 预算 税务 房产证 申请表 附件 参考文献 研究计划 \
        实验结果 设计稿 标志 宣传资料 海报 教学大纲 新建文件夹 屏幕截图 库存情况 送货单 月度总结 周报 人事通知 请假条 数据分析";
    const TW: &str = "會議記錄 報告 照片 旅行 最終版 合約書 報價單 簡報檔案 履歷表 薪資單 行程表 公司簡介 提案 發票 家庭照片 婚禮 \
        畢業論文 上課筆記 考試題目 音樂 影片 備份 安裝程式 使用說明 客戶名單 預算 稅務 申請表 附件 參考文獻 研究計畫 \
        實驗結果 設計稿 標誌 宣傳資料 海報 教學大綱 新增資料夾 螢幕截圖 庫存情況 送貨單 月度總結 週報 人事通知 請假單 數據分析";

    fn enc(codec: &str, s: &str) -> Vec<u8> {
        let Codec::Std(e) = Codec::from_name(codec).unwrap() else { panic!() };
        let (b, _, bad) = e.encode(s);
        assert!(!bad, "{codec}로 쓸 수 없는 표본: {s}");
        b.into_owned()
    }

    /// 결정적 난수.
    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % n
        }
    }

    /// 수용 기준: 언어별 1,000개 표본(이름 5개 이상)에서 1순위 정확도 99% 이상.
    /// 표본은 낱말을 섞어 만들고, 시스템 언어는 일부러 주지 않는다.
    #[test]
    fn fr_arc_021_accuracy_on_generated_corpus() {
        for (codec, words) in [("cp949", KO), ("shift-jis", JA), ("gbk", ZH), ("big5", TW)] {
            let words: Vec<&str> = words.split_whitespace().collect();
            let mut rng = Rng(7);
            let mut good = 0;
            for _ in 0..1000 {
                let names: Vec<Vec<u8>> = (0..5 + rng.below(4))
                    .map(|i| {
                        let ext = ["txt", "pdf", "docx", "jpg"][rng.below(4)];
                        let (a, b) = (words[rng.below(words.len())], words[rng.below(words.len())]);
                        enc(codec, &if i % 2 == 0 { format!("{a}.{ext}") } else { format!("{a}_{b} {i}.{ext}") })
                    })
                    .collect();
                let g = guess(names.iter().map(|n| n.as_slice()), "en");
                good += (g.codec.id() == codec) as u32;
            }
            assert!(good >= 990, "{codec}: {good}/1000");
        }
    }

    #[test]
    fn fr_arc_021_locale_is_a_prior_not_a_rule() {
        let ko = enc("cp949", "자료");
        assert_eq!(guess([ko.as_slice()].into_iter(), "ko-KR").codec.id(), "cp949");
        // 일본어 표본이 충분하면 한국어 시스템에서도 일본어다.
        let ja: Vec<_> = JA.split_whitespace().take(6).map(|w| enc("shift-jis", w)).collect();
        let g = guess(ja.iter().map(|n| n.as_slice()), "ko");
        assert_eq!(g.codec.id(), "shift-jis");
        assert!(!g.ambiguous);
    }

    #[test]
    fn fr_arc_022_names_are_one_sample() {
        // 홀로는 애매한 이름도 같은 압축 파일의 다른 이름이 정해 준다.
        let hard = enc("cp949", "뷁");
        let easy = enc("cp949", "회의록 최종 수정본.docx");
        let g = guess([hard.as_slice(), easy.as_slice()].into_iter(), "en");
        assert_eq!((g.codec.id().as_str(), g.ambiguous), ("cp949", false));
    }

    #[test]
    fn fr_arc_023_short_samples_are_ambiguous() {
        // 두 글자뿐인 일본어 이름은 확신하지 않는다 (시나리오 2).
        let g = guess([enc("shift-jis", "桜花").as_slice()].into_iter(), "ko");
        assert!(g.ambiguous, "{:?}", g.ranked);
        assert!(g.ranked.len() > 1);
        assert!(g.ranked.windows(2).all(|w| w[0].1 >= w[1].1));
        // 시나리오 1: 한국어 시스템의 평범한 한글 이름은 확신한다.
        let names = [enc("cp949", "회의 자료/발표자료.pptx"), enc("cp949", "회의 자료/예산안 최종.xlsx")];
        let g = guess(names.iter().map(|n| n.as_slice()), "ko");
        assert_eq!((g.codec.id().as_str(), g.ambiguous), ("cp949", false));
    }

    #[test]
    fn fr_arc_021_ascii_utf8_and_cp437() {
        let g = guess([b"readme.txt".as_slice()].into_iter(), "ko");
        assert_eq!((g.confidence, g.ambiguous), (1.0, false));
        let g = guess(["보고서.txt".as_bytes(), "写真.jpg".as_bytes()].into_iter(), "en");
        assert_eq!(g.codec.id(), "utf-8");
        assert!(!g.ambiguous);
        // "résumé.txt", "Müller.doc"
        let g = guess([b"r\x82sum\x82.txt".as_slice(), b"M\x81ller.doc".as_slice()].into_iter(), "en");
        assert_eq!(g.codec.id(), "cp437");
        assert_eq!(g.codec.decode(b"r\x82sum\x82"), "résumé");
    }

    #[test]
    fn fr_arc_024_every_listed_encoding_resolves() {
        for n in CANDIDATES.iter().chain(&OTHERS) {
            let c = Codec::from_name(n).unwrap_or_else(|| panic!("{n}"));
            assert_eq!(&c.id(), n);
        }
        assert!(Codec::from_name("utf-16le").is_none());
        assert!(Codec::from_name("nope").is_none());
        let raw = enc("cp949", "문서.txt");
        let s = sample_names([raw.as_slice(), b"a.txt"].into_iter(), 3);
        assert_eq!(s.len(), 1);
        let g = guess(s.iter().copied(), "ko");
        let c = candidates(&g.ranked, &s);
        assert!(c.iter().any(|c| c.encoding == "cp949" && c.samples == ["문서.txt"]));
    }

    #[test]
    fn guess_is_fast_enough() {
        let names: Vec<_> = (0..10_000).map(|i| enc("cp949", &format!("폴더/보고서 자료 {i}.txt"))).collect();
        let t = std::time::Instant::now();
        guess(names.iter().map(|n| n.as_slice()), "ko");
        // 예산은 릴리스에서 20 ms다. 디버그 빌드에서는 크게 어긋나지 않는지만 본다.
        assert!(t.elapsed().as_millis() < 1500);
    }
}

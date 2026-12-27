use pinyin::ToPinyinMulti;

// 拼音数据结构，包含全拼、首字母以及它们到原文索引的映射表
//
// full_is_char_end / init_is_char_end：与 full / init 等长的标记位，
// full[i]（或 init[i]）是某个汉字拼音的【最后一个字母】时为 true。
// matcher 用它判定"拼满一个完整汉字"，给予 PINYIN_WORD_BONUS 额外奖励，
// 于是 zl / zli / zliang / zengliang 会随完整度自然递增分数。
// 隐形墙 '\x01' 与跳过非中文的位置一律置 false。
#[derive(Clone, Debug, Default)]
pub struct PinyinData {
    pub full: String,
    pub init: String,
    pub full_map: Vec<usize>,
    pub init_map: Vec<usize>,
    pub full_is_char_end: Vec<bool>,
    pub init_is_char_end: Vec<bool>,
}

/// 单次遍历获取全拼和首字母（包含多音字），并建立字符到原文的索引映射
/// 1. 多音字之间插入隐形墙 '\x01'，防止跨读音匹配 (如 重庆 -> chong\x01qing，防止 qingchong 匹配)
/// 2. 非中文字符不进拼音串，仅以墙分隔：避免空格/标点占槽位导致跨词误命中
///    (如 "hi good" 的 init 应为 "h\x01g" 而非 "h g"，否则 hg 会靠跳过空格命中)
/// 3. 同时维护 *_is_char_end，标记每个汉字拼音的末字母位置（见结构体注释）
pub fn get_pinyin_pair(text: &str) -> PinyinData {
    let mut full = String::new();
    let mut init = String::new();
    let mut full_map = Vec::new();
    let mut init_map = Vec::new();
    let mut full_is_char_end = Vec::new();
    let mut init_is_char_end = Vec::new();

    // 追加一堵墙：不对应任何原文字符，matcher 里不可跨越、不可命中
    fn push_wall(
        full: &mut String,
        init: &mut String,
        full_map: &mut Vec<usize>,
        init_map: &mut Vec<usize>,
        full_is_char_end: &mut Vec<bool>,
        init_is_char_end: &mut Vec<bool>,
    ) {
        full.push('\x01');
        init.push('\x01');
        full_map.push(usize::MAX);
        init_map.push(usize::MAX);
        full_is_char_end.push(false);
        init_is_char_end.push(false);
    }

    for (orig_idx, c) in text.chars().enumerate() {
        if let Some(multi) = c.to_pinyin_multi() {
            let mut is_first_pron = true;
            for p in multi {
                let plain = p.plain();

                // 多音字之间插入隐形墙
                if !is_first_pron {
                    push_wall(
                        &mut full,
                        &mut init,
                        &mut full_map,
                        &mut init_map,
                        &mut full_is_char_end,
                        &mut init_is_char_end,
                    );
                }

                let plain_chars: Vec<char> = plain.chars().collect();
                let n = plain_chars.len();
                for (k, ch) in plain_chars.iter().enumerate() {
                    full.push(*ch);
                    full_map.push(orig_idx);
                    full_is_char_end.push(k + 1 == n); // 该汉字拼音的末字母
                }
                if let Some(first) = plain_chars.first() {
                    init.push(*first);
                    init_map.push(orig_idx);
                    // 首字母串里，这个字母本身就是该汉字的完整表示 -> 视为字尾
                    init_is_char_end.push(true);
                }

                is_first_pron = false;
            }
        } else if !full.is_empty() {
            // 非中文：不进拼音串，只留墙标记分隔
            // 条件 !full.is_empty() 避免开头非中文产生前导墙
            push_wall(
                &mut full,
                &mut init,
                &mut full_map,
                &mut init_map,
                &mut full_is_char_end,
                &mut init_is_char_end,
            );
        }
    }

    PinyinData {
        full,
        init,
        full_map,
        init_map,
        full_is_char_end,
        init_is_char_end,
    }
}

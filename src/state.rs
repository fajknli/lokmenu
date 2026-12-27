// src/state.rs

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use crate::config::Config;
use crate::matcher;

pub struct State {
    pub items: Vec<String>,
    pub query: String,
    pub cursor_pos: usize,
    pub pinyin_cache: HashMap<usize, crate::pinyin::PinyinData>,
    pub history: HashMap<String, u32>,
    pub preedit: String,
    pub filtered_items: Vec<usize>,
    pub highlights: Vec<HashSet<usize>>,
    pub selected_idx: usize,
    pub scroll_offset: usize,
    pub input_scroll: i32,        // 输入行视口左边界（像素）
    pub selected_col_offset: i32, // 选中结果行的水平偏移（像素）
    pub visible_lines: u32,
    pub marked_items: HashSet<usize>,
    pub null_sep: bool,
    pub output: Option<String>,
    pub output_indices: Vec<usize>,
    pub selected_original_idx: Option<usize>,
    pub exit_code: Option<i32>,
    pub need_redraw: bool,
    pub no_history: bool,
    pub no_confirm: bool,
    pub password: bool,
}

// 获取历史记录文件路径
fn get_history_path() -> Option<PathBuf> {
    let base = if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        PathBuf::from(xdg)
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".cache")
    } else {
        return None;
    };
    Some(base.join("lokmenu_history"))
}

impl State {
    pub fn new(items: Vec<String>, config: &Config) -> Self {
        let mut pinyin_cache = HashMap::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let has_cjk = item.chars().any(|c| matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2A6DF));
            if has_cjk {
                pinyin_cache.insert(idx, crate::pinyin::get_pinyin_pair(item));
            }
        }

        let mut history = HashMap::new();
        // Add this if statement to skip reading the file entirely
        if !config.no_history {
            if let Some(path) = get_history_path() {
                if let Ok(content) = std::fs::read_to_string(&path) {
                    for line in content.lines() {
                        if let Some((count, name)) = line.split_once('\t') {
                            if let Ok(c) = count.parse::<u32>() {
                                history.insert(name.to_string(), c);
                            }
                        }
                    }
                }
            }
        }

        let mut state = Self {
            items,
            pinyin_cache,
            history,
            query: String::new(),
            cursor_pos: 0,
            preedit: String::new(),
            filtered_items: Vec::new(),
            highlights: Vec::new(),
            selected_idx: 0,
            scroll_offset: 0,
            input_scroll: 0,
            selected_col_offset: 0,
            visible_lines: config.lines,
            marked_items: HashSet::new(),
            null_sep: config.null,
            output: None,
            output_indices: Vec::new(),
            selected_original_idx: None,
            exit_code: None,
            need_redraw: true,
            no_history: config.no_history,
            no_confirm: config.no_confirm,
            password: config.password,
        };
        state.update_filter();
        state
    }

    pub fn update_filter(&mut self) {
        if self.query.is_empty() {
            if self.no_history {
                // 禁用历史：直接按原始标准输入顺序排列
                self.filtered_items = (0..self.items.len()).collect();
            } else {
                let mut indexed_items: Vec<(usize, &String)> = self.items.iter().enumerate().collect();
                indexed_items.sort_by(|a, b| {
                    let h_a = self.history.get(a.1).map_or(0, |&c| c);
                    let h_b = self.history.get(b.1).map_or(0, |&c| c);
                    // 先按频率降序，频率相同按字母升序，保证每次打开列表顺序稳定
                    h_b.cmp(&h_a).then_with(|| a.1.cmp(b.1))
                });
                self.filtered_items = indexed_items.iter().map(|(i, _)| *i).collect();
            }
            self.highlights = vec![HashSet::new(); self.items.len()];
        } else {
            let items: Vec<&str> = self.items.iter().map(|s| s.as_str()).collect();
            let results = matcher::filter(&items, &self.pinyin_cache, &self.history, &self.query);
            self.filtered_items = results.iter().map(|r| r.original_idx).collect();
            self.highlights = results.iter().map(|r| r.highlight_indices.clone()).collect();
        }

        if self.selected_idx >= self.filtered_items.len() {
            self.selected_idx = 0;
        }
        self.adjust_scroll();
        self.need_redraw = true;
    }

    pub fn select_current(&mut self, multi_select: bool) {
        if self.password {
            self.output = Some(self.query.clone());
            self.output_indices = Vec::new();
            self.selected_original_idx = Some(usize::MAX);
            self.exit_code = Some(0);
            return;
        }
        if (multi_select || self.no_confirm) && !self.marked_items.is_empty() {
            let mut result: Vec<String> = Vec::new();
            let mut indices = Vec::new();
            for (idx, item) in self.items.iter().enumerate() {
                if self.marked_items.contains(&idx) {
                    result.push(item.clone());
                    indices.push(idx);
                }
            }
            let sep = if self.null_sep { "\0" } else { "\n" };
            self.output = Some(result.join(sep));
            self.output_indices = indices;
            self.selected_original_idx = Some(usize::MAX);
            self.exit_code = Some(0);
            return;
        }

        // no-confirm：无标记/锁定 → 输出 query 原文
        if self.no_confirm {
            self.output = Some(self.query.clone());
            self.output_indices = Vec::new();
            self.selected_original_idx = Some(usize::MAX);
            self.exit_code = Some(0);
            return;
        }

        // multi-select：无标记 → 输出 query（只认 marks，不兜底光标行）
        if multi_select {
            self.output = Some(self.query.clone());
            self.output_indices = Vec::new();
            self.selected_original_idx = Some(usize::MAX);
            self.exit_code = Some(0);
            return;
        }

        if let Some(&idx) = self.filtered_items.get(self.selected_idx) {
            let item_text = &self.items[idx];

            // 更新历史记录
            if !self.no_history {
                *self.history.entry(item_text.clone()).or_insert(0) += 1;

                // 准备写入文件的内容
                if let Some(path) = get_history_path() {
                    let mut entries: Vec<(String, u32)> = self.history.iter().map(|(k, &v)| (k.clone(), v)).collect();
                    entries.sort_by(|a, b| b.1.cmp(&a.1));
                    entries.truncate(1000);

                    let content: String = entries.iter()
                        .map(|(k, v)| format!("{}\t{}", v, k))
                        .collect::<Vec<_>>()
                        .join("\n");

                    if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
                    let _ = std::fs::write(&path, content);
                }
            }

            self.output = Some(item_text.clone());
            self.output_indices = vec![idx];
            self.selected_original_idx = Some(idx);
        } else {
            self.output = Some(self.query.clone());
            self.output_indices = Vec::new();
            self.selected_original_idx = Some(usize::MAX);
        }
        self.exit_code = Some(0);
    }

    // 将字符索引转为字节索引
    fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
        s.char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or_else(|| s.len())
    }

    // 零分配在光标处插入字符
    pub fn push_char(&mut self, c: char) {
        let byte_idx = Self::char_to_byte_idx(&self.query, self.cursor_pos);
        self.query.insert(byte_idx, c);
        self.cursor_pos += 1;
        self.update_filter();
    }

    // 零分配删除光标前的一个字符
    pub fn backspace(&mut self) {
        if self.cursor_pos > 0 {
            let byte_idx = Self::char_to_byte_idx(&self.query, self.cursor_pos - 1);
            self.query.remove(byte_idx);
            self.cursor_pos -= 1;
            self.update_filter();
        }
    }

    pub fn clear_query(&mut self) {
        if !self.query.is_empty() {
            self.query.clear();
            self.cursor_pos = 0;
            self.update_filter();
        }
    }

    // 纯迭代器计算，零分配向左删除一个单词
    pub fn delete_word_left(&mut self) {
        if self.cursor_pos == 0 { return; }

        let byte_offset = Self::char_to_byte_idx(&self.query, self.cursor_pos);
        let mut start_byte_idx = 0;
        let mut found_word = false;

        // 使用 char_indices 倒序遍历，避开 Chars 不能 take().rev() 的问题
        let mut iter = self.query.char_indices().rev().take_while(|(i, _)| *i < byte_offset);

        for (i, c) in iter.by_ref() {
            if !c.is_whitespace() {
                found_word = true;
                start_byte_idx = i;
            } else if found_word {
                // 碰到空格说明单词结束，起始删除位置是空格的下一个字符
                start_byte_idx = i + c.len_utf8();
                break;
            }
        }

        if found_word {
            self.query.drain(start_byte_idx..byte_offset);
            self.cursor_pos = self.query[..start_byte_idx].chars().count();
        } else {
            // 全是空格或者遇到行首
            self.query.drain(0..byte_offset);
            self.cursor_pos = 0;
        }
        self.update_filter();
    }

    // 零分配删到行首
    pub fn delete_to_start(&mut self) {
        if self.cursor_pos > 0 {
            let byte_idx = Self::char_to_byte_idx(&self.query, 0);
            let end_byte_idx = Self::char_to_byte_idx(&self.query, self.cursor_pos);
            self.query.drain(byte_idx..end_byte_idx);
            self.cursor_pos = 0;
            self.update_filter();
        }
    }

    // 零分配删到行尾
    pub fn delete_to_end(&mut self) {
        let char_len = self.query.chars().count();
        if self.cursor_pos < char_len {
            let byte_start = Self::char_to_byte_idx(&self.query, self.cursor_pos);
            self.query.drain(byte_start..);
            self.update_filter();
        }
    }

    // 零分配处理输入法提交的字符串
    pub fn commit_str(&mut self, s: &str) {
        if !s.is_empty() {
            let byte_idx = Self::char_to_byte_idx(&self.query, self.cursor_pos);
            self.query.insert_str(byte_idx, s);
            self.cursor_pos += s.chars().count();
            self.update_filter();
        }
        self.preedit.clear();
    }

    pub fn set_preedit(&mut self, s: &str) {
        self.preedit = s.to_string();
        self.need_redraw = true;
    }

    pub fn clear_preedit(&mut self) {
        self.preedit.clear();
        self.need_redraw = true;
    }

    // 向左跳过一个单词
    pub fn move_word_left(&mut self) {
        if self.cursor_pos == 0 { return; }
        let chars: Vec<char> = self.query.chars().collect();

        // 1. 如果光标左边是空格，先跳过所有空格
        while self.cursor_pos > 0 && chars[self.cursor_pos - 1].is_whitespace() {
            self.cursor_pos -= 1;
        }
        // 2. 跳过非空格字符（即单词本体）
        while self.cursor_pos > 0 && !chars[self.cursor_pos - 1].is_whitespace() {
            self.cursor_pos -= 1;
        }
        self.need_redraw = true;
    }

    // 向右跳过一个单词
    pub fn move_word_right(&mut self) {
        let len = self.query.chars().count();
        if self.cursor_pos >= len { return; }
        let chars: Vec<char> = self.query.chars().collect();

        // 1. 如果光标当前位置是空格，先跳过所有空格
        while self.cursor_pos < len && chars[self.cursor_pos].is_whitespace() {
            self.cursor_pos += 1;
        }
        // 2. 跳过非空格字符（即单词本体）
        while self.cursor_pos < len && !chars[self.cursor_pos].is_whitespace() {
            self.cursor_pos += 1;
        }
        self.need_redraw = true;
    }

    // --- 光标移动方法 ---
    pub fn cursor_left(&mut self) {
        if self.cursor_pos > 0 { self.cursor_pos -= 1; self.need_redraw = true; }
    }
    pub fn cursor_right(&mut self) {
        if self.cursor_pos < self.query.chars().count() { self.cursor_pos += 1; self.need_redraw = true; }
    }
    pub fn cursor_start(&mut self) {
        if self.cursor_pos != 0 { self.cursor_pos = 0; self.need_redraw = true; }
    }
    pub fn cursor_end(&mut self) {
        let len = self.query.chars().count();
        if self.cursor_pos != len { self.cursor_pos = len; self.need_redraw = true; }
    }

    // --- 列表移动方法 ---
    pub fn move_up(&mut self) {
        if self.selected_idx > 0 { self.selected_idx -= 1; self.selected_col_offset = 0; self.adjust_scroll(); self.need_redraw = true; }
    }
    pub fn move_down(&mut self) {
        if self.selected_idx + 1 < self.filtered_items.len() { self.selected_idx += 1; self.selected_col_offset = 0; self.adjust_scroll(); self.need_redraw = true; }
    }
    pub fn move_down_by(&mut self, n: usize) {
        if self.filtered_items.is_empty() { return; }
        self.selected_idx = (self.selected_idx + n).min(self.filtered_items.len() - 1);
        self.selected_col_offset = 0;
        self.adjust_scroll(); self.need_redraw = true;
    }
    pub fn move_up_by(&mut self, n: usize) {
        if self.filtered_items.is_empty() { return; }
        self.selected_idx = self.selected_idx.saturating_sub(n);
        self.selected_col_offset = 0;
        self.adjust_scroll(); self.need_redraw = true;
    }

    pub fn toggle_mark(&mut self) {
        if let Some(&idx) = self.filtered_items.get(self.selected_idx) {
            if !self.marked_items.insert(idx) { self.marked_items.remove(&idx); }
            self.need_redraw = true;
        }
    }

    /// 单选确认：锁定当前高亮项（复用 marks，保证 ≤1）；已锁定当前则解除
    pub fn confirm_single(&mut self) {
        if let Some(&idx) = self.filtered_items.get(self.selected_idx) {
            if self.marked_items.contains(&idx) {
                self.marked_items.remove(&idx);
            } else {
                self.marked_items.clear();
                self.marked_items.insert(idx);
            }
            self.need_redraw = true;
        }
    }

    fn adjust_scroll(&mut self) {
        let visible = self.visible_lines as usize;
        if self.filtered_items.is_empty() { self.scroll_offset = 0; return; }
        if self.selected_idx < self.scroll_offset { self.scroll_offset = self.selected_idx; }
        else if self.selected_idx >= self.scroll_offset + visible { self.scroll_offset = self.selected_idx - visible + 1; }
    }

    pub fn set_input_scroll(&mut self, v: i32) {
        if v >= 0 { self.input_scroll = v; }
    }

    /// Emacs 式水平滚动：point 留在 [view_l, view_r] 内，越界才最小移动；
    /// 结果夹在 [0, max_scroll]。纯函数，便于单测/变异检验。
    pub fn anchored_scroll(
        prev: i32, anchor_x: i32, cursor_w: i32,
        view_l: i32, view_r: i32, max_scroll: i32,
    ) -> i32 {
        let mut s = prev;
        if anchor_x + cursor_w - s > view_r { s = anchor_x + cursor_w - view_r; }
        if anchor_x - s < view_l { s = anchor_x - view_l; }
        s.clamp(0, max_scroll)
    }

    // 滚动只看文本总宽度：没填满 → 不滚（scroll=0，文本完全不动）；
    // 填满后 → 锁在 content_w + 1 - visible_w，光标钉在右端。
    pub fn update_input_scroll(&mut self, content_w: i32, visible_w: i32) {
        let max_scroll = (content_w + 1 - visible_w).max(0);
        if self.input_scroll > max_scroll { self.input_scroll = max_scroll; }
        if self.input_scroll < 0 { self.input_scroll = 0; }
    }
    // 选中结果行：把首个高亮字符滚进视口；无高亮则归零
    pub fn update_selected_col_offset(&mut self, visible_w: i32, char_w: i32, min_hl_char: Option<usize>) {
        let cw = char_w.max(1);
        match min_hl_char {
            Some(ch) => {
                let hl_px = ch as i32 * cw;
                let margin = cw * 2;
                if hl_px < self.selected_col_offset + margin
                    || hl_px > self.selected_col_offset + visible_w - margin
                {
                    self.selected_col_offset = (hl_px - margin).max(0);
                }
            }
            None => self.selected_col_offset = 0,
        }
    }

    pub fn cancel(&mut self) {
        self.exit_code = Some(1);
    }
}

#[cfg(test)]
mod tests {
    use super::State;
    const VL: i32 = 17; const VR: i32 = 783; const CW: i32 = 2;
    fn cw(n: i32) -> i32 { 8 + n * 9 }
    fn maxs(n: i32) -> i32 { (cw(n) + 1 - 792).max(0) }

    #[test]
    fn typing_at_end_pins_to_max() {
        assert_eq!(State::anchored_scroll(0, cw(100), CW, VL, VR, maxs(100)), 117);
    }
    #[test]
    fn in_view_motion_does_not_scroll() {
        let s0 = maxs(100);
        assert_eq!(State::anchored_scroll(s0, cw(100) - 45, CW, VL, VR, maxs(100)), s0);
    }
    #[test]
    fn left_edge_scrolls_minimally() {
        let s0 = maxs(100);
        let s1 = State::anchored_scroll(s0, s0 + VL - 9, CW, VL, VR, maxs(100));
        assert_eq!(s0 - s1, 9); // 恰好一格
    }
    #[test]
    fn home_zero_end_max() {
        assert_eq!(State::anchored_scroll(maxs(100), 8, CW, VL, VR, maxs(100)), 0);
        assert_eq!(State::anchored_scroll(0, cw(100), CW, VL, VR, maxs(100)), maxs(100));
    }
    #[test]
    fn backspace_pulls_text_right() {
        let s1 = State::anchored_scroll(maxs(100), cw(99), CW, VL, VR, maxs(99));
        assert_eq!(s1, maxs(99));
        assert!(s1 < maxs(100));
    }
}

//! 区域 / 语义侦测（20 §3）：从 A11y 节点树提出 Scroll 区域与压在它上面的浮层（goal-fix R1）。
//! 输入是 host 的全量节点树 JSON（`A11y.dump` 的格式，录制的 `trees/NNNN.json` 也是它），所以 B 端与 bench 共用同一份实现。
//! 这里只“提案”：像素只能否决（enc.rs），不得凭像素新切区域。
use crate::hash::Mask;
use crate::wire::Rect;
use serde_json::Value;

/// 区域的有效列：掩掉右缘滚动条窄带 `sb_w`，以及压在滚动区之上的 `Fixed` 浮层所占列（`occluders` 为列区间）。
/// M1 整屏一个 `Fixed` 区域，`sb_w = 0`、无浮层 → 整行有效。
pub fn column_mask(w: u32, sb_w: u32, occluders: &[(u32, u32)]) -> Mask {
    let mut m: Vec<(u32, u32)> = occluders.to_vec();
    if sb_w > 0 { m.push((w.saturating_sub(sb_w), w)) }
    Mask::excluding(w, &m)
}

/// A11y 提案：Scroll 矩形 + 浮层候选 + 身份
#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    /// 滚动节点的屏幕矩形（宽度一律整屏由编码器处理）
    pub rect: Rect,
    /// 滚动节点的身份（窗口标题 + 类名 + resource-id）：变了 = 换了页面 / 容器；没变但 bounds 变了 = 折叠顶栏一类（R2）
    pub key: String,
    /// A11y 报的该容器还能不能往下 / 往上滚
    pub dirs: Option<(bool, bool)>,
    /// 压在滚动区上的浮层（屏幕坐标，已和滚动矩形求交）：搜索卡片、FAB、底栏
    pub overlays: Vec<Rect>,
    /// 滚动节点外面还套着可滚动的祖先（嵌套滚动：外层先收起顶栏再滚内层）
    pub nested: bool,
}

fn bounds(n: &Value) -> Option<[i64; 4]> {
    let b = n["b"].as_array()?; if b.len() < 4 { return None }
    Some([b[0].as_i64()?, b[1].as_i64()?, b[2].as_i64()?, b[3].as_i64()?])
}
fn area(b: &[i64; 4]) -> i64 { (b[2] - b[0]).max(0) * (b[3] - b[1]).max(0) }
fn inter(a: &[i64; 4], b: &[i64; 4]) -> [i64; 4] { [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])] }
fn visible(n: &Value) -> bool { n["hidden"].as_bool() != Some(true) }
fn vscroll(n: &Value) -> bool {
    let tag = format!("{}{}", n["cls"].as_str().unwrap_or(""), n["id"].as_str().unwrap_or(""));
    n["scroll"].as_bool() == Some(true) && visible(n) && !["horizontal", "pager"].iter().any(|k| tag.to_lowercase().contains(k))
        && bounds(n).map_or(false, |b| b[3] - b[1] >= 200)
}
/// 有没有可见的“内容”（文字、描述、可点、图片类）：空的全屏容器不算浮层
fn has_content(n: &Value) -> bool {
    if !visible(n) { return false }
    let cls = n["cls"].as_str().unwrap_or("");
    if n["text"].is_string() || n["desc"].is_string() || n["click"].as_bool() == Some(true) || cls.contains("Image") || cls.contains("Button") { return true }
    n["kids"].as_array().map_or(false, |k| k.iter().any(has_content))
}

/// 从节点树提出 Scroll 区域与浮层。`legacy` = f454dbb 以来的旧规则（最大面积的竖直可滚节点、无浮层），给回归对照用（R8）。
/// 新规则（R1）：
/// - 滚动节点：最大面积的竖直可滚节点；若它的子树里还有可滚节点且面积 ≥ 它的一半，取最内层那个（外层多半是收顶栏的容器）
/// - 浮层：与滚动节点同窗口、**不在它子树里、也不是它的祖先**、在绘制顺序上位于它之后（兄弟分支序号更大），与它相交且有内容的分支。
///   分支本身覆盖滚动区 ≥ 60% 时往下拆（全屏的浮层容器）；拆到叶子仍很大就不要（宁可漏，不能把整个滚动区当浮层）
pub fn propose(tree: &Value, legacy: bool) -> Option<Proposal> {
    let wins = tree["windows"].as_array()?;
    // 1. 所有竖直可滚节点：(窗口序号, 路径)
    let mut cands: Vec<(usize, Vec<usize>, [i64; 4])> = vec![];
    fn walk(n: &Value, path: &mut Vec<usize>, wi: usize, out: &mut Vec<(usize, Vec<usize>, [i64; 4])>) {
        if vscroll(n) { out.push((wi, path.clone(), bounds(n).unwrap())) }
        if let Some(k) = n["kids"].as_array() { for (i, c) in k.iter().enumerate() { path.push(i); walk(c, path, wi, out); path.pop(); } }
    }
    for (wi, w) in wins.iter().enumerate() { if w["root"].is_object() { walk(&w["root"], &mut vec![], wi, &mut cands) } }
    let best = cands.iter().max_by_key(|c| area(&c.2))?.clone();
    let mut pick = best.clone(); let mut nested = false;
    if !legacy {
        // 最内层的大可滚后代
        let inner = cands.iter().filter(|c| c.0 == best.0 && c.1.len() > best.1.len() && c.1.starts_with(&best.1) && area(&c.2) * 2 >= area(&best.2))
            .max_by_key(|c| c.1.len());
        if let Some(i) = inner { pick = i.clone(); nested = true }
        else { nested = cands.iter().any(|c| c.0 == best.0 && c.1.len() < best.1.len() && best.1.starts_with(&c.1)) }
    }
    let node_at = |wi: usize, p: &[usize]| -> &Value { let mut n = &wins[wi]["root"]; for &i in p { n = &n["kids"][i] } n };
    let sn = node_at(pick.0, &pick.1);
    let b = pick.2;
    let rect = Rect { x: b[0].max(0) as u32, y: b[1].max(0) as u32, w: (b[2] - b[0]).max(0) as u32, h: (b[3] - b[1]).max(0) as u32 };
    let dirs = sn["scrollDirs"].as_str().map(|d| (d.contains('F'), d.contains('B')));
    let key = format!("{}|{}|{}", wins[pick.0]["title"].as_str().unwrap_or(""), sn["cls"].as_str().unwrap_or(""), sn["id"].as_str().unwrap_or(""));
    let mut overlays: Vec<Rect> = vec![];
    if !legacy {
        // 2. 沿祖先链，每层取排在滚动分支之后的兄弟
        let sa = area(&b).max(1);
        fn collect(n: &Value, sb: &[i64; 4], sa: i64, out: &mut Vec<[i64; 4]>) {
            let Some(nb) = bounds(n) else { return };
            let i = inter(&nb, sb); if area(&i) == 0 || !has_content(n) { return }
            if area(&i) * 10 >= sa * 6 { if let Some(k) = n["kids"].as_array() { for c in k { collect(c, sb, sa, out) } } return }
            out.push(i);
        }
        let mut raw: Vec<[i64; 4]> = vec![];
        for d in 0..pick.1.len() {
            let parent = node_at(pick.0, &pick.1[..d]); let idx = pick.1[d];
            if let Some(k) = parent["kids"].as_array() { for c in &k[idx + 1..] { collect(c, &b, sa, &mut raw) } }
        }
        for r in raw { if r[2] > r[0] && r[3] > r[1] { overlays.push(Rect { x: r[0] as u32, y: r[1] as u32, w: (r[2] - r[0]) as u32, h: (r[3] - r[1]) as u32 }) } }
    }
    Some(Proposal { rect, key, dirs, overlays, nested })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn m1_default_is_full_row() { assert_eq!(column_mask(1080, 0, &[]).ranges, vec![(0, 1080)]); }
    #[test] fn sb_and_fab_are_masked() { assert_eq!(column_mask(100, 8, &[(40, 60)]).ranges, vec![(0, 40), (60, 92)]); }

    fn n(cls: &str, b: [i64; 4], extra: Value, kids: Vec<Value>) -> Value {
        let mut v = serde_json::json!({"cls": cls, "b": b, "kids": kids});
        if let Value::Object(m) = extra { for (k, x) in m { v[k] = x } }
        v
    }
    fn tree(root: Value) -> Value { serde_json::json!({"windows": [{"title": "T", "root": root}]}) }

    #[test] fn fab_and_search_card_after_list_are_overlays_bottom_nav_outside_is_not() {
        // SAI 备份页的形状
        let list = n("RecyclerView", [0, 0, 1080, 2493], serde_json::json!({"scroll": true, "id": "rv"}), vec![n("TextView", [0, 0, 1080, 200], serde_json::json!({"text": "a"}), vec![])]);
        let card = n("FrameLayout", [26, 5, 1059, 173], serde_json::json!({}), vec![n("EditText", [166, 32, 930, 146], serde_json::json!({"text": "搜索"}), vec![])]);
        let fab = n("Button", [390, 2325, 690, 2472], serde_json::json!({"text": "筛选器", "click": true}), vec![]);
        let nav = n("FrameLayout", [0, 2493, 1080, 2640], serde_json::json!({"desc": "nav"}), vec![]);
        let t = tree(n("FrameLayout", [0, 0, 1080, 2640], serde_json::json!({}), vec![n("FrameLayout", [0, 0, 1080, 2493], serde_json::json!({}), vec![list, card, fab]), nav]));
        let p = propose(&t, false).unwrap();
        assert_eq!(p.rect, Rect { x: 0, y: 0, w: 1080, h: 2493 });
        assert_eq!(p.overlays, vec![Rect { x: 26, y: 5, w: 1033, h: 168 }, Rect { x: 390, y: 2325, w: 300, h: 147 }]);
        assert!(propose(&t, true).unwrap().overlays.is_empty());
    }
    #[test] fn inner_list_is_picked_over_full_screen_wrapper_and_nav_is_overlay() {
        // LibChecker 的形状：外层可滚的全屏容器套着 appbar + 列表 + 底栏
        let list = n("RecyclerView", [0, 168, 1080, 2640], serde_json::json!({"scroll": true, "id": "list", "scrollDirs": "F"}), vec![]);
        let nav = n("FrameLayout", [0, 2425, 1080, 2640], serde_json::json!({"click": true}), vec![]);
        let appbar = n("LinearLayout", [0, 0, 1080, 168], serde_json::json!({}), vec![n("TextView", [42, 45, 342, 122], serde_json::json!({"text": "LibChecker"}), vec![])]);
        let wrap = n("ScrollView", [0, 0, 1080, 2640], serde_json::json!({"scroll": true, "id": "container"}), vec![appbar, n("ViewPager", [0, 168, 1080, 2640], serde_json::json!({}), vec![list]), nav]);
        let p = propose(&tree(wrap.clone()), false).unwrap();
        assert_eq!(p.rect.y, 168); assert!(p.nested); assert_eq!(p.dirs, Some((true, false)));
        assert_eq!(p.overlays, vec![Rect { x: 0, y: 2425, w: 1080, h: 215 }]);
        assert!(p.key.ends_with("|list"));
        assert_eq!(propose(&tree(wrap), true).unwrap().rect.y, 0);   // 旧规则：整屏
    }
    #[test] fn empty_full_screen_container_is_not_an_overlay_but_its_fab_child_is() {
        let list = n("RecyclerView", [0, 0, 1080, 2000], serde_json::json!({"scroll": true}), vec![]);
        let layer = n("FrameLayout", [0, 0, 1080, 2000], serde_json::json!({}), vec![n("ImageButton", [900, 1800, 1040, 1940], serde_json::json!({"click": true}), vec![])]);
        let p = propose(&tree(n("FrameLayout", [0, 0, 1080, 2000], serde_json::json!({}), vec![list, layer])), false).unwrap();
        assert_eq!(p.overlays, vec![Rect { x: 900, y: 1800, w: 140, h: 140 }]);
    }
    #[test] fn siblings_drawn_before_the_list_are_not_overlays() {
        let bg = n("ImageView", [0, 0, 1080, 400], serde_json::json!({}), vec![]);
        let list = n("RecyclerView", [0, 0, 1080, 2000], serde_json::json!({"scroll": true}), vec![]);
        assert!(propose(&tree(n("FrameLayout", [0, 0, 1080, 2000], serde_json::json!({}), vec![bg, list])), false).unwrap().overlays.is_empty());
    }
}

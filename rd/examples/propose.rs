//! 调试：对一棵节点树（`hc.mjs '{"cmd":"tree","full":true}'` 的输出或录制的 trees/NNNN.json）打印 A11y 区域提案
fn main() {
    for f in std::env::args().skip(1) {
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
        let t = if v["tree"].is_object() { &v["tree"] } else { &v };
        println!("{f}\n  new    {:?}\n  legacy {:?}", rd::region::propose(t, false), rd::region::propose(t, true));
    }
}

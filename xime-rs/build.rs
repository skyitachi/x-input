fn main() {
    // 只编译 ui/all.slint：它把候选窗与设置页汇总成一个模块。
    // 直接分别 compile 两个文件的话，后一次会盖掉前一次生成的模块
    // （`include_modules!()` 只拿到最后一份，表现为找不到 CandidateBar）。
    println!("cargo:rerun-if-changed=ui/all.slint");
    println!("cargo:rerun-if-changed=ui/candidate.slint");
    println!("cargo:rerun-if-changed=ui/settings.slint");
    slint_build::compile("ui/all.slint").expect("Slint UI 编译失败");
}

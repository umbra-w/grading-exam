//! 把 ui/app.slint 编译成 Rust 模块，并把生成文件路径交给 lib 使用。
//! 同时用 windres 把应用图标嵌进 exe（GNU 工具链走 windres，MSVC 走 rc.exe）。

use std::{env, path::PathBuf, process::Command};

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo:rerun-if-changed=ui/app.slint");
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config(manifest.join("ui/app.slint"), config).expect("编译 app.slint 失败");

    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let generated = std::fs::read_dir(&out)
        .into_iter()
        .flatten()
        .flatten()
        .find(|e| e.path().extension().is_some_and(|x| x == "rs"))
        .map(|e| e.path())
        .expect("slint-build 没有生成 .rs 文件");
    println!("cargo:rustc-env=SLINT_UI_RS={}", generated.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let icon = manifest.join("assets/icon.ico");
        if icon.exists() {
            println!("cargo:rerun-if-changed={}", icon.display());
            let mut rc_text = format!(
                "1 ICON \"{}\"\n",
                icon.display().to_string().replace('\\', "\\\\")
            );
            // A 版金色折角星猫任务栏图标（按任务栏背景命名）：3 = 深色任务栏，4 = 浅色任务栏
            for (id, file) in [
                (3, "assets/taskbar-dark.ico"),
                (4, "assets/taskbar-light.ico"),
            ] {
                let p = manifest.join(file);
                if p.exists() {
                    println!("cargo:rerun-if-changed={}", p.display());
                    rc_text.push_str(&format!(
                        "{id} ICON \"{}\"\n",
                        p.display().to_string().replace('\\', "\\\\")
                    ));
                }
            }
            let rc = out.join("starpaper.rc");
            std::fs::write(&rc, rc_text).unwrap();
            let (mut cmd, artifact) = if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
                let res = out.join("starpaper.res");
                let mut cmd = Command::new("rc.exe");
                cmd.args(["/nologo", "/fo"]).arg(&res).arg(&rc);
                (cmd, res)
            } else {
                let obj = out.join("starpaper-icon.o");
                let mut cmd = Command::new("windres");
                cmd.arg(&rc).args(["-O", "coff", "-o"]).arg(&obj);
                (cmd, obj)
            };
            if cmd.status().map(|s| s.success()).unwrap_or(false) {
                println!("cargo:rustc-link-arg={}", artifact.display());
            } else {
                // 没装 windres 不阻塞构建，只是 exe 用系统默认图标。
                println!("cargo:warning=未找到 windres/rc.exe，exe 将使用系统默认图标");
            }
        }
    }
}

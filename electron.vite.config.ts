import { resolve } from 'node:path';
import { defineConfig, externalizeDepsPlugin } from 'electron-vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  main: {
    plugins: [
      // ★ electron-store 12 是 ESM-only。externalize 之后 CJS 产物里会变成
      //   require("electron-store").default —— 在 require(ESM) 的互操作下拿到的
      //   不是构造器，实机报「electron_store.default is not a constructor」，
      //   主进程在 whenReady 之后立刻抛错。把它打进 bundle 交给 rollup 处理互操作。
      externalizeDepsPlugin({ exclude: ['electron-store'] }),
    ],
    build: {
      rollupOptions: {
        input: { index: resolve(__dirname, 'src/main/main.ts') },
        output: {
          // ★ 必须与 preload 同样处理：package.json 是 "type": "module"，
          //   名为 .js 的产物会被 Node 按 ESM 解析，而 Electron 的 electron 模块
          //   在 ESM 下不提供具名导出 —— 启动即报
          //   「does not provide an export named 'BrowserWindow'」。
          //   实测这不是崩溃码，而是模块格式错误：窗口根本没机会创建。
          format: 'cjs',
          entryFileNames: '[name].cjs',
        },
      },
    },
    resolve: {
      alias: { '@shared': resolve(__dirname, 'src/shared') },
    },
  },
  preload: {
    plugins: [externalizeDepsPlugin()],
    build: {
      rollupOptions: {
        // 两个 preload：主界面 API，以及注入阅卷页的拾取器
        input: {
          index: resolve(__dirname, 'src/preload/index.ts'),
          viewer: resolve(__dirname, 'src/preload/viewer.ts'),
        },
        output: {
          // 阅卷页 preload 需要传统脚本格式注入，不能是 ESM
          format: 'cjs',
          // ★ 必须是 .cjs，不能是 .js。
          //   打包后的 package.json 带 "type": "module"，所以名为 .js 的文件会被
          //   Node 按 ESM 解析，而这里产出的内容是 CJS（`require("electron")`），
          //   于是 Electron 加载 preload 时直接抛
          //   「ReferenceError: require is not defined in ES module scope」。
          //   后果不是报错退出，而是 window.gradingExam 不存在 → 渲染层白屏
          //   → 窗口随即消失，正是"窗口一闪而过"的真因（2026-10-26 实测定位）。
          entryFileNames: '[name].cjs',
        },
      },
    },
    resolve: {
      alias: { '@shared': resolve(__dirname, 'src/shared') },
    },
  },
  renderer: {
    root: resolve(__dirname, 'src/renderer'),
    plugins: [react()],
    build: {
      rollupOptions: {
        input: { index: resolve(__dirname, 'src/renderer/index.html') },
      },
    },
    resolve: {
      alias: {
        '@shared': resolve(__dirname, 'src/shared'),
        '@': resolve(__dirname, 'src/renderer'),
      },
    },
  },
});
// Evaluated in the contestant's Electron MAIN process only, through the main-process Node
// inspector (--inspect; lib-w.ts launchElectron), right after launch. (Packaged Electron ignores
// NODE_OPTIONS=--require, so a preload file cannot be used.) Windowed bench only:
//  - BrowserWindow.show() -> showInactive() + floating level + fixed bounds
//    (MXW_WINDOW="x,y,w,h", top-left origin), so a window appears without
//    activating the app or taking focus from the user's frontmost app, and is not
//    occluded (an occluded window pauses rAF);
//  - focus()/app.focus() become no-ops.
"use strict";
if (process.versions.electron && process.type === "browser") {
  try {
    const { app, BrowserWindow } = require("electron");
    const b = (process.env.MXW_WINDOW || "").split(",").map(Number);
    const bounds =
      b.length === 4 && b.every(Number.isFinite)
        ? { x: b[0], y: b[1], width: b[2], height: b[3] }
        : null;
    const proto = BrowserWindow.prototype;
    const showInactive = proto.showInactive;
    proto.show = function () {
      try {
        if (bounds) this.setBounds(bounds);
      } catch {}
      try {
        this.setAlwaysOnTop(true, "floating");
      } catch {}
      return showInactive.call(this);
    };
    proto.focus = function () {};
    app.focus = function () {};
    const mark = (k) => {
      try {
        process.stderr.write(`[mxw-preload] ${k} ${Date.now()}\n`);
      } catch {}
    };
    mark("installed");
    app.on("browser-window-created", () => mark("browser-window-created"));
  } catch (e) {
    try {
      process.stderr.write(`[mxw-preload] failed: ${e && e.stack}\n`);
    } catch {}
  }
}

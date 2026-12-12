// Xime Focus Bridge —— 把焦点应用推给 xime。
//
// 为什么需要它：KWin 不允许普通客户端知道「现在哪个窗口有焦点」。
// org.kde.KWin 上的两个方法都不可用于自动化——getWindowInfo 要一个没人
// 发放的窗口 UUID，queryWindowInfo 会让鼠标变成准星等用户点一下。所以只能
// 反过来：脚本跑在 KWin 进程里（天然能看到焦点），主动通过 D-Bus 推给 xime。
//
// 只读 resourceClass —— 与 X11 的 WM_CLASS 是同一个字符串，所以 KDE 的
// Wayland 会话、X11 会话、XWayland 应用三种情况下 [apps] 规则可以共用一套写法。
// 不读标题、不读窗口内容、不碰输入。

var BUS = "org.xime.Focus";
var PATH = "/Focus";
var IFACE = "org.xime.Focus";

function push(win) {
    var cls = "";
    if (win && win.resourceClass) {
        cls = String(win.resourceClass);
    }
    // 空字符串是有意义的：告诉 xime「现在没有窗口有焦点」，让它清掉缓存，
    // 免得把上一个应用的模式套到新上下文上。
    callDBus(BUS, PATH, IFACE, "SetActiveApp", cls);
}

function pushActive() {
    push(workspace.activeWindow);
}

workspace.windowActivated.connect(function (win) {
    push(win);
});

// XWayland 应用（如 LibreOffice）会在不失去焦点的情况下改写 WM_CLASS，
// 此时 windowActivated 不会再发。挂上属性变更信号补上这一种。
try {
    workspace.windowActivated.connect(function (win) {
        if (!win) {
            return;
        }
        try {
            win.resourceClassChanged.connect(function () {
                if (workspace.activeWindow === win) {
                    push(win);
                }
            });
        } catch (e) {
            // 老版本 KWin 没这个信号，忽略即可
        }
    });
} catch (e) {
}

// 定时重推：xime 可能在脚本之后才启动（谁先起来不确定），那时这一次推送
// 会因为总线名还没人占而丢掉。两秒一次的重推把顺序问题彻底抹平，代价是
// 每两秒一个本地 D-Bus 调用，可以忽略。
try {
    var keepalive = new QTimer();
    keepalive.interval = 2000;
    keepalive.timeout.connect(pushActive);
    keepalive.start();
} catch (e) {
}

// 脚本装载时先报一次当前焦点
pushActive();

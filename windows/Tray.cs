// SPDX-License-Identifier: MIT
using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;

namespace OpenCoT {
    public sealed class Instance {
        public bool installed { get; set; }
        public bool configured { get; set; }
        public bool valid { get; set; }
        public bool key { get; set; }
        public bool fallback { get; set; }
        public bool account { get; set; }
        public bool telegram { get; set; }
        public string service { get; set; }
        public string state { get; set; }
        public int pid { get; set; }
        public string version { get; set; }
        public string latest { get; set; }
        public bool available { get; set; }
    }

    static class Agent {
        internal const string Title = "OpenCoT Agent";
        internal static readonly string Root = AppDomain.CurrentDomain.BaseDirectory;
        internal static readonly string Home = Path.GetFullPath(Environment.GetEnvironmentVariable("OPENCOT_AGENT_HOME")
            ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".opencot-agent"));
        internal static readonly string Node = Path.Combine(Root, "node.exe");
        internal static readonly string Identity = WindowsIdentity.GetCurrent().User.Value;
        internal static readonly string Channel = @"Local\OpenCoT.Agent." + Identity + "." + BitConverter.ToString(
            SHA256.Create().ComputeHash(Encoding.UTF8.GetBytes((Root + "|" + Home).ToLowerInvariant())), 0, 12);

        internal static void Show(string message) {
            MessageBox.Show(message, Title, MessageBoxButtons.OK, MessageBoxIcon.Information);
        }

        internal static bool Ask(string message) {
            return MessageBox.Show(message, Title, MessageBoxButtons.YesNo, MessageBoxIcon.Question,
                MessageBoxDefaultButton.Button2) == DialogResult.Yes;
        }

        internal static ProcessStartInfo ProcessInfo(string command) {
            var p = new ProcessStartInfo(Node, command) {
                UseShellExecute = false, CreateNoWindow = true, WorkingDirectory = Root,
                RedirectStandardOutput = true, RedirectStandardError = true,
                StandardOutputEncoding = Encoding.UTF8, StandardErrorEncoding = Encoding.UTF8
            };
            p.EnvironmentVariables.Remove("NODE_OPTIONS");
            p.EnvironmentVariables.Remove("NODE_PATH");
            p.EnvironmentVariables["OPENCOT_AGENT_HOME"] = Home;
            return p;
        }

        // All commands are fixed verbs. Credentials only go through the child environment.
        internal static Instance Run(string command, string[] credentials = null) {
            bool helper = command == "inspect" || command == "check";
            var p = ProcessInfo(helper ? "windows/shell.mjs " + command : "src/cli.mjs " + command + " --json");
            if (credentials != null) {
                p.EnvironmentVariables["OPENCOT_AGENT_API_KEY"] = credentials[0];
                p.EnvironmentVariables["OPENCOT_AGENT_FALLBACK_API_KEY"] = credentials[1];
                p.EnvironmentVariables["OPENCOT_AGENT_TELEGRAM_TOKEN"] = credentials[2];
            }
            using (var proc = Process.Start(p)) {
                var output = proc.StandardOutput.ReadToEndAsync();
                var errors = proc.StandardError.ReadToEndAsync();
                if (!proc.WaitForExit(command == "check" ? 50000 : 125000)) {
                    proc.Kill();
                    throw new TimeoutException("操作超时，请查看实例状态。");
                }
                if (proc.ExitCode != 0) {
                    string msg = helper ? (command == "check" ? "无法连接 GitHub 检查更新。" : "无法读取实例状态。") :
                        errors.Result.Trim();
                    throw new InvalidOperationException(msg.Length > 500 ? "操作未完成，请检查实例配置和权限。" : msg);
                }
                return helper ? new JavaScriptSerializer().Deserialize<Instance>(output.Result) : null;
            }
        }

        static string[] Credentials(Instance state) {
            var fields = new TextBox[3];
            var result = new string[] { "", "", "" };
            bool[] needed = { state.key, state.fallback, state.telegram };
            using (var dialog = new Form { Text = "Windows 服务凭据", Width = 490, StartPosition = FormStartPosition.CenterScreen,
                    FormBorderStyle = FormBorderStyle.FixedDialog, MinimizeBox = false, MaximizeBox = false,
                    Font = SystemFonts.MessageBoxFont, AutoScaleMode = AutoScaleMode.Dpi }) {
                int y = 20;
                dialog.Controls.Add(new Label { Left = 20, Top = y, AutoSize = true, Text = "请为独立服务身份重新输入所需凭据。" });
                y += 32;
                for (int i = 0; i < fields.Length; i++) {
                    if (!needed[i]) continue;
                    dialog.Controls.Add(new Label { Left = 20, Top = y, AutoSize = true,
                        Text = new [] { "主模型密钥或独立 Token", "备用模型密钥", "Telegram 机器人令牌" }[i] });
                    fields[i] = new TextBox { Left = 20, Top = y + 22, Width = 428, UseSystemPasswordChar = true };
                    dialog.Controls.Add(fields[i]);
                    y += 64;
                }
                if (y == 52) return result;
                var ok = new Button { Text = "确认安装", Left = 230, Top = y, Width = 106, Height = 32, DialogResult = DialogResult.OK };
                var cancel = new Button { Text = "取消", Left = 348, Top = y, Width = 100, Height = 32, DialogResult = DialogResult.Cancel };
                dialog.Controls.Add(ok);
                dialog.Controls.Add(cancel);
                dialog.AcceptButton = ok;
                dialog.CancelButton = cancel;
                dialog.ClientSize = new Size(470, y + 52);
                if (dialog.ShowDialog() != DialogResult.OK) return null;
                for (int i = 0; i < fields.Length; i++) if (needed[i]) {
                    result[i] = fields[i].Text.Trim();
                    if (result[i].Length == 0) throw new ArgumentException("缺少服务凭据。");
                }
                return result;
            }
        }

        static int ControlService(string action) {
            if (!new WindowsPrincipal(WindowsIdentity.GetCurrent()).IsInRole(WindowsBuiltInRole.Administrator))
                throw new InvalidOperationException("需要管理员权限。");
            var state = Run("inspect");
            if (action == "install") {
                if (!state.valid || state.installed) throw new InvalidOperationException("先配置模型并检查服务状态。");
                var credentials = Credentials(state);
                if (credentials == null) return 2;
                bool running = state.state == "ready";
                if (running) Run("stop");
                try { Run("service install", credentials); }
                catch {
                    if (running && !Run("inspect").installed) Run("start");
                    throw;
                }
            } else if (action == "start" || action == "stop" || action == "restart" || action == "uninstall") {
                Run("service " + action);
            } else throw new ArgumentException();
            return 0;
        }

        internal static bool Elevate(string action) {
            // UAC must not silently switch the profile to a different administrator.
            string path = Convert.ToBase64String(Encoding.UTF8.GetBytes(Home));
            using (var admin = Process.Start(new ProcessStartInfo(Application.ExecutablePath,
                "--service-action " + action + " " + Identity + " " + path) {
                    UseShellExecute = true, Verb = "runas", WorkingDirectory = Root })) {
                admin.WaitForExit();
                return admin.ExitCode == 0;
            }
        }

        static void Signal(string command) {
            EventWaitHandle e;
            if (EventWaitHandle.TryOpenExisting(Channel + command, out e))
                using (e) e.Set();
        }

        // Keep unrelated npm instances and independent SCM deployments intact.
        static int Prepare(bool uninstall) {
            if (uninstall && Run("inspect").installed) return 3;
            Signal("quit");
            using (var gate = new Mutex(false, Channel)) {
                try { if (!gate.WaitOne(12000)) return 2; }
                catch (AbandonedMutexException) { }
                try {
                    Instance state = Run("inspect");
                    if (state.installed) return uninstall ? 3 : 0;
                    if (state.pid > 0) using (var worker = Process.GetProcessById(state.pid)) {
                        if (String.Equals(worker.MainModule.FileName, Node, StringComparison.OrdinalIgnoreCase)) {
                            Run("stop");
                            if (!worker.WaitForExit(12000)) return 2;
                        }
                    }
                    return 0;
                } finally { gate.ReleaseMutex(); }
            }
        }

        [STAThread]
        public static int Main(string[] args) {
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            string act = args.Length == 0 ? "--open" : args[0];
            try {
                if (act == "--service-action" && args.Length == 4 && args[2] == Identity &&
                    args[3] == Convert.ToBase64String(Encoding.UTF8.GetBytes(Home))) return ControlService(args[1]);
                if (act == "--prepare-update" || act == "--prepare-remove") return Prepare(act == "--prepare-remove");
                if (act == "--quit") { Signal("quit"); return 0; }
                if (act != "--open" && act != "--startup" && act != "--install-service")
                    throw new ArgumentException("请使用原 Windows 用户确认服务管理。");
                using (var gate = new Mutex(false, Channel)) {
                    bool owned;
                    try { owned = gate.WaitOne(0); } catch (AbandonedMutexException) { owned = true; }
                    if (!owned) {
                        if (act != "--startup") Signal(act == "--open" ? "open" : "install");
                        return 0;
                    }
                    try { using (var tray = new Tray(act)) Application.Run(tray); }
                    finally { gate.ReleaseMutex(); }
                }
                return 0;
            } catch (Exception e) {
                if (!act.StartsWith("--prepare-")) Show(e.GetBaseException().Message);
                return 1;
            }
        }
    }

    sealed class Tray : ApplicationContext {
        readonly NotifyIcon icon;
        readonly ContextMenuStrip menu = new ContextMenuStrip();
        readonly System.Windows.Forms.Timer events = new System.Windows.Forms.Timer { Interval = 250 };
        readonly EventWaitHandle open = new EventWaitHandle(false, EventResetMode.AutoReset, Agent.Channel + "open");
        readonly EventWaitHandle quit = new EventWaitHandle(false, EventResetMode.AutoReset, Agent.Channel + "quit");
        readonly EventWaitHandle install = new EventWaitHandle(false, EventResetMode.AutoReset, Agent.Channel + "install");
        readonly ToolStripItem status, toggle;
        Process console;
        bool busy, closing, waiting;
        int ticks;
        string pending;

        internal Tray(string act) {
            icon = new NotifyIcon { Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath), Text = Agent.Title,
                ContextMenuStrip = menu, Visible = true };
            status = menu.Items.Add("正在连接…");
            status.Enabled = false;
            menu.Items.Add(new ToolStripSeparator());
            Add("打开管理控制台", "console").Font = new Font(menu.Font, FontStyle.Bold);
            menu.Items.Add(new ToolStripSeparator());
            Add("启动服务", "start");
            Add("停止服务", "stop");
            Add("重启服务", "restart");
            Add("查看运行状态", "status");
            menu.Items.Add(new ToolStripSeparator());
            toggle = Add("管理 Windows 服务…", "manage");
            Add("检查更新", "check");
            menu.Items.Add(new ToolStripSeparator());
            Add("退出托盘", "quit");
            icon.DoubleClick += (s,e) => Dispatch("open");
            pending = act == "--startup" ? "startup" : act == "--install-service" ? "install" : "open";
            events.Tick += Tick;
            events.Start();
        }

        ToolStripItem Add(string label, string action) {
            return menu.Items.Add(label, null, (s,e) => Dispatch(action));
        }

        void Tick(object sender, EventArgs e) {
            if (quit.WaitOne(0)) closing = true;
            if (busy) return;
            if (closing) { ExitThread(); return; }
            if (install.WaitOne(0)) pending = "install";
            if (open.WaitOne(0)) pending = "open";
            if (pending != null) {
                string command = pending;
                pending = null;
                Dispatch(command);
            } else if (++ticks % (waiting ? 12 : 120) == 0) Dispatch("refresh");
        }

        void EndConsole() {
            if (console == null) return;
            try {
                if (!console.HasExited) {
                    console.StandardInput.Close();
                    if (!console.WaitForExit(3000)) console.Kill();
                }
            } catch (InvalidOperationException) { }
            catch (IOException) { }
            console.Dispose();
            console = null;
        }

        async Task Browser() {
            if (console == null || console.HasExited) {
                EndConsole();
                var info = Agent.ProcessInfo("windows/shell.mjs console");
                info.RedirectStandardInput = true;
                console = Process.Start(info);
                console.BeginErrorReadLine();
            }
            try {
                console.StandardInput.WriteLine("open");
                var reply = console.StandardOutput.ReadLineAsync();
                if (await Task.WhenAny(reply, Task.Delay(15000)) != reply) throw new TimeoutException();
                string url = await reply;
                if (!Regex.IsMatch(url ?? "", @"\Ahttp://127\.0\.0\.1:[1-9]\d{0,4}/#[a-f0-9]{64}\z") ||
                    new Uri(url).Port < 1) throw new InvalidOperationException();
                Process.Start(new ProcessStartInfo(url) { UseShellExecute = true });
            } catch {
                EndConsole();
                throw new InvalidOperationException("无法打开本机控制台，请检查默认浏览器、实例配置和目录权限。");
            }
        }

        void Notice(string message) {
            icon.ShowBalloonTip(4500, Agent.Title, message, ToolTipIcon.Info);
        }

        static Task<Instance> Run(string command) {
            return Task.Run(() => Agent.Run(command));
        }

        void Display(Instance state) {
            string mode = state.installed ? "Windows 服务" : "本机实例";
            string label = !state.configured ? "待配置" : !state.valid ? "配置异常" :
                state.state == "ready" ? "运行中" : state.state == "stopped" ? "已停止" : "正在连接";
            icon.Text = Agent.Title + " · " + label;
            status.Text = mode + "   ·   " + label;
            toggle.Text = state.installed ? "移除 Windows 服务…" : "注册 Windows 服务…";
        }

        async Task Manage(Instance state, bool requested) {
            if (requested && state.installed) { Agent.Show("此实例已注册 Windows 服务。"); return; }
            if (!state.installed && !state.valid) {
                waiting = true;
                Notice("请在控制台保存模型配置，随后确认注册系统服务。");
                return;
            }
            waiting = false;
            string action = state.installed ? "uninstall" : "install";
            string prompt = state.installed ? "停止并移除该 Windows 服务？\n配置、会话、任务和记忆将保留。" :
                "将此实例注册为开机自动启动的 Windows 服务？\n运行中的普通实例会先停止。服务使用单独的凭据，注销后继续运行。";
            if (!Agent.Ask(prompt + "\n\n" + Agent.Home)) return;
            if (await Task.Run(() => Agent.Elevate(action))) {
                Agent.Show(state.installed ? "已移除 Windows 服务。可从托盘启动普通实例。" :
                    state.account ? "服务已注册，请在控制台的「账号与模型」为服务身份登录 OpenCoT ID。" :
                    "已注册 Windows 服务并启动。");
            }
        }

        async Task Change(Instance state, string action) {
            if (action != "stop" && !state.valid) {
                Notice("请先在控制台完成模型配置。");
                await Browser();
                return;
            }
            if (state.installed) {
                await Task.Run(() => Agent.Elevate(action));
            } else {
                if (action == "stop" || action == "restart") await Run("stop");
                if (action == "start" || action == "restart") await Run("start");
            }
        }

        async void Dispatch(string cmd) {
            if (cmd == "quit") { closing = true; return; }
            if (busy) { if (cmd == "open" || cmd == "console") pending = cmd; return; }
            busy = true;
            try {
                if (cmd == "console") { await Browser(); return; }
                if (cmd == "check") {
                    var update = await Run("check");
                    if (!update.available) Agent.Show("已是最新版本。当前安装版本 v" + Application.ProductVersion);
                    else if (Agent.Ask("发现新版本 v" + update.latest + "，打开 GitHub 发布页？"))
                        Process.Start("https://github.com/opencots/opencot-agent/releases/latest");
                    return;
                }
                var state = await Run("inspect");
                Display(state);
                if (cmd == "refresh") {
                    if (waiting && state.valid) await Manage(state, true);
                    return;
                }
                if (cmd == "open" || cmd == "startup") {
                    if (state.valid && state.state == "stopped" && (!state.installed || cmd == "open")) {
                        try { await Change(state, "start"); }
                        catch { Notice("自动启动未完成，请在控制台检查模型凭据或服务权限。"); }
                    }
                    if (cmd == "open") await Browser();
                } else if (cmd == "install" || cmd == "manage") {
                    if (!state.valid && !state.installed) await Browser();
                    await Manage(state, cmd == "install");
                    if (cmd == "install" && state.valid) await Browser();
                } else if (cmd == "status") {
                    Agent.Show(status.Text + "\n安装版本  v" + Application.ProductVersion +
                        (state.pid > 0 ? "\n运行版本  v" + state.version + "\n进程  " + state.pid : "") +
                        "\n\n数据目录\n" + Agent.Home);
                    return;
                } else await Change(state, cmd);
                Display(await Run("inspect"));
            } catch (Exception e) {
                if (cmd == "refresh" || cmd == "startup") status.Text = "暂时无法读取实例状态";
                else Agent.Show(e.GetBaseException().Message);
            } finally { busy = false; }
        }

        protected override void Dispose(bool disposing) {
            if (disposing) {
                events.Dispose();
                icon.Visible = false;
                icon.Dispose();
                menu.Dispose();
                EndConsole();
                open.Dispose();
                quit.Dispose();
                install.Dispose();
            }
            base.Dispose(disposing);
        }
    }
}

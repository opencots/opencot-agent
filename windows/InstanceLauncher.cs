// SPDX-License-Identifier: MIT
using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using System.Text;
using System.Text.RegularExpressions;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Win32;

namespace OpenCoT {
    // Home is selected through the local registry CLI. Never use a caller's
    // directory, a menu label or a shortcut argument as the profile path.
    public sealed class InstanceEntry {
        public string name { get; set; }
        public string home { get; set; }
        public bool primary { get; set; }
        public bool archived { get; set; }
        public bool configured { get; set; }
        public bool service { get; set; }
        public string state { get; set; }

        public override string ToString() { return name; }

        internal void Validate() {
            InstanceLauncher.CheckName(name);
            string expected = primary ? Agent.DataRoot : Path.Combine(Agent.DataRoot, "instances", name);
            if (primary != (name == "默认") || !String.Equals(expected, home, StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException("实例目录不匹配，请核对实例清单。");
        }
        internal string StateLabel {
            get {
                if (archived) return "已归档";
                if (!configured) return "待配置";
                return state == "ready" ? "运行中" : state == "stopped" ? "已停止" : "请检查";
            }
        }
    }

    public sealed class InstanceList {
        public InstanceEntry[] instances { get; set; }
    }

    static class InstanceLauncher {
        internal static void CheckName(string name) {
            // Check argument safety here. The CLI also validates the complete
            // Windows filename policy and performs filesystem collision checks.
            if (String.IsNullOrEmpty(name) || name.Length > 32 || name.StartsWith("-") ||
                name.Trim() != name || !Regex.IsMatch(name, @"\A(?:[\p{L}0-9_ -]|[\ud840-\ud8bf][\udc00-\udfff])+\z"))
                throw new ArgumentException("请填写 1 至 32 个汉字、英文字母、数字或下划线，可在中间使用空格和短横线。");
        }

        internal static string Suffix(string name) {
            if (name == "默认") return "";
            CheckName(name);
            return " --instance \"" + name + "\"";
        }

        static T Invoke<T>(string operation, string name) {
            string args = "src/cli.mjs instance " + operation;
            if (name != null) {
                CheckName(name);
                args += " \"" + name + "\"";
                if (operation != "resolve") args += " --confirm";
            }
            using (var child = Process.Start(Agent.ProcessInfo(args + " --json", Agent.DataRoot))) {
                var output = child.StandardOutput.ReadToEndAsync();
                var errors = child.StandardError.ReadToEndAsync();
                if (!child.WaitForExit(125000)) {
                    child.Kill();
                    throw new TimeoutException("未收到响应，请刷新实例列表后核对。");
                }
                if (child.ExitCode != 0) {
                    string reason = errors.Result.Trim();
                    throw new InvalidOperationException(reason.Length == 0 || reason.Length > 500 ?
                        "实例操作失败，请检查名称、运行状态及目录权限。" : reason);
                }
                return new JavaScriptSerializer().Deserialize<T>(output.Result);
            }
        }
        internal static InstanceEntry[] List() {
            var entries = Invoke<InstanceList>("list", null).instances;
            foreach (var item in entries) item.Validate();
            return entries;
        }
        internal static InstanceEntry Command(string action, string name) {
            CheckName(name);
            var item = Invoke<InstanceEntry>(action, name);
            item.Validate();
            if (!String.Equals(item.name, name, StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException("实例名称不匹配。");
            return item;
        }

        internal static void Launch(string action, string name) {
            var start = new ProcessStartInfo(Application.ExecutablePath, "--" + action + Suffix(name)) {
                UseShellExecute = false, WorkingDirectory = Agent.Root
            };
            start.EnvironmentVariables["OPENCOT_AGENT_HOME"] = Agent.DataRoot;
            using (Process.Start(start)) { }
        }
        internal static void PetOn(string home) {
            using (var child = Process.Start(Agent.ProcessInfo("windows/pet.mjs enable", home))) {
                child.BeginErrorReadLine();
                child.BeginOutputReadLine();
                if (!child.WaitForExit(15000)) {
                    child.Kill();
                    throw new TimeoutException("设置桌宠超时。");
                }
                if (child.ExitCode != 0) throw new InvalidOperationException("无法启用桌宠，请在实例托盘中重试。");
            }
        }

        internal static void FirstFolder(string home, string path) {
            if (String.IsNullOrEmpty(path)) return;
            var info=Agent.ProcessInfo("windows/shell.mjs first-folder",home);
            info.EnvironmentVariables["OPENCOT_INITIAL_FOLDER"]=path;
            using (var child=Process.Start(info)) {
                child.BeginErrorReadLine();
                child.BeginOutputReadLine();
                if (!child.WaitForExit(15000) || child.ExitCode!=0)
                    throw new InvalidOperationException("未保存工作目录，请选择本机普通目录，避开系统、实例数据和链接。已有配置保持不变。");
            }
        }
        internal static InstanceEntry Create(string name, bool desktop, bool startup, bool pet, string workspace=null) {
            if (name == "默认") throw new InvalidOperationException("默认实例保留原数据目录，请使用其他名称。");
            CheckName(name);
            var item = Command("create", name);
            try {
                FirstFolder(item.home,workspace);
                if (pet) PetOn(item.home);
                Shortcuts.SetLinks(item, desktop);
                if (startup) Shortcuts.SetLogin(item, true);
            } catch (Exception e) {
                throw new InvalidOperationException("实例已创建。部分选项未生效，请在管理中心重新设置。\n" + e.Message);
            }
            return item;
        }
    }

    static class Shortcuts {
        const string Run = @"Software\Microsoft\Windows\CurrentVersion\Run";
        static string LoginKey(InstanceEntry entry) {
            entry.Validate();
            return entry.primary ? "OpenCoTAgent" : "OpenCoTAgent-" + entry.name;
        }
        internal static string LoginCommand(InstanceEntry entry) {
            return "\"" + Application.ExecutablePath + "\" --startup" + InstanceLauncher.Suffix(entry.name);
        }
        internal static bool LoginEnabled(InstanceEntry entry) {
            using (var key = Registry.CurrentUser.OpenSubKey(Run)) {
                return key != null && LoginCommand(entry).Equals(key.GetValue(LoginKey(entry)));
            }
        }
        internal static void SetLogin(InstanceEntry entry, bool enable) {
            string id = LoginKey(entry), command = LoginCommand(entry);
            using (var key = enable ? Registry.CurrentUser.CreateSubKey(Run) : Registry.CurrentUser.OpenSubKey(Run,true)) {
                if (key == null) return;
                object existing = key.GetValue(id, null, RegistryValueOptions.DoNotExpandEnvironmentNames);
                if (existing != null && !command.Equals(existing)) {
                    if (enable) throw new InvalidOperationException("已存在不同的同名登录项，请先检查。");
                    return;
                }
                if (enable) {
                    if (command.Length > 259) throw new InvalidOperationException("登录命令过长，请缩短安装路径。");
                    key.SetValue(id, command);
                } else if (existing != null) key.DeleteValue(id, false);
            }
        }

        [ComImport, Guid("00021401-0000-0000-C000-000000000046")]
        class ShellLink { }
        [ComImport, Guid("000214F9-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface IShellLink {
            void GetPath([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder path, int count, IntPtr data, uint flags);
            void GetIDList(out IntPtr item);
            void SetIDList(IntPtr item);
            void GetDescription(IntPtr value, int count);
            void SetDescription([MarshalAs(UnmanagedType.LPWStr)] string value);
            void GetWorkingDirectory(IntPtr value, int count);
            void SetWorkingDirectory([MarshalAs(UnmanagedType.LPWStr)] string value);
            void GetArguments([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder args, int count);
            void SetArguments([MarshalAs(UnmanagedType.LPWStr)] string args);
            void GetHotkey(out short value);
            void SetHotkey(short value);
            void GetShowCmd(out int value);
            void SetShowCmd(int value);
            void GetIconLocation(IntPtr icon, int count, out int index);
            void SetIconLocation([MarshalAs(UnmanagedType.LPWStr)] string icon, int index);
            void SetRelativePath([MarshalAs(UnmanagedType.LPWStr)] string path, uint reserved);
            void Resolve(IntPtr owner, uint flags);
            void SetPath([MarshalAs(UnmanagedType.LPWStr)] string path);
        }

        // Only the exact target + reviewed arguments belong to this installation.
        // Save to a new file and move without overwrite to avoid replacing a link
        // that appeared after inspection. Never follow a junction in its place.
        internal static bool Link(string directory, InstanceEntry entry, bool? enable) {
            entry.Validate();
            if (entry.primary || String.IsNullOrWhiteSpace(directory) || !Directory.Exists(directory))
                throw new InvalidOperationException("不能更新该目录中的快捷方式。");
            var dest = Path.Combine(directory, "OpenCoT Agent - " + entry.name + ".lnk");
            string command = "--open" + InstanceLauncher.Suffix(entry.name);
            bool exists = File.Exists(dest);
            if (!exists && enable != true) return false;
            object link = new ShellLink();
            try {
                var data = (IShellLink)link;
                var file = (IPersistFile)link;
                if (exists) {
                    bool owned = false;
                    if ((File.GetAttributes(dest) & FileAttributes.ReparsePoint) == 0) {
                        try { file.Load(dest, 0); }
                        catch (COMException) {
                            if (enable == true) throw new InvalidOperationException("同名快捷方式无法识别，请先检查。");
                            return false;
                        }
                        var path = new StringBuilder(2048);
                        var args = new StringBuilder(2048);
                        data.GetPath(path, path.Capacity, IntPtr.Zero, 4);
                        data.GetArguments(args, args.Capacity);
                        owned = String.Equals(path.ToString(), Application.ExecutablePath, StringComparison.OrdinalIgnoreCase) &&
                            command == args.ToString();
                    }
                    if (!owned && enable == true)
                        throw new InvalidOperationException("已有同名快捷方式，请先检查并重命名。");
                    if (owned && enable == false) File.Delete(dest);
                    return owned && enable != false;
                }
                string temp = Path.Combine(directory, Guid.NewGuid().ToString("N") + ".lnk");
                try {
                    data.SetPath(Application.ExecutablePath);
                    data.SetWorkingDirectory(Agent.Root);
                    data.SetArguments(command);
                    data.SetDescription("打开智能体 · " + entry.name);
                    file.Save(temp, false);
                    File.Move(temp, dest);
                } finally { if (File.Exists(temp)) File.Delete(temp); }
                return true;
            } finally { Marshal.FinalReleaseComObject(link); }
        }

        internal static string Desktop { get { return Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory); } }
        static string Menu { get { return Environment.GetFolderPath(Environment.SpecialFolder.Programs); } }
        internal static void SetLinks(InstanceEntry entry, bool desktop) {
            Link(Menu, entry, true);
            if (desktop) Link(Desktop, entry, true);
        }
        internal static void Remove(InstanceEntry entry) {
            if (entry.primary) return;
            SetLogin(entry, false);
            Link(Menu, entry, false);
            Link(Desktop, entry, false);
        }
    }
}

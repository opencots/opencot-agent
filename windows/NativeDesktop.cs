// SPDX-License-Identifier: MIT
// OpenCoT native Windows helper. It has no listener, model, plugin or file API.
// The host owns the approval ticket. This process additionally binds one mutation
// to one recent observation, revalidates it and never replays ambiguous delivery.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Automation;
using Forms = System.Windows.Forms;
using Map = System.Collections.Generic.Dictionary<string, object>;

internal static class NativeDesktop
{
    const int MaxText = 2000, MaxPixels = 34000000, MaxNodes = 180;
    static readonly JavaScriptSerializer Json = new JavaScriptSerializer { MaxJsonLength = 6300000, RecursionLimit = 18 };
    static readonly UTF8Encoding Utf8 = new UTF8Encoding(false, true);
    static readonly Stopwatch Clock = Stopwatch.StartNew();
    static readonly int Session = Process.GetCurrentProcess().SessionId;
    static readonly int ThisPid = Process.GetCurrentProcess().Id;
    static readonly string UserSid = WindowsIdentity.GetCurrent().User.Value;
    static readonly Dictionary<IntPtr, Target> Windows = new Dictionary<IntPtr, Target>();
    static readonly Dictionary<string, Receipt> Receipts = new Dictionary<string, Receipt>();
    static readonly Regex Sensitive = new Regex(
        @"password|passcode|passkey|credential|bitwarden|1password|keepass|windows security|security code|verification code|access token|pin code|card number|credit card|banking|administrator|payment|opencot agent|sign[- ]?in|log[- ]?in|密码|口令|验证码|密钥|支付|付款|转账|银行卡|管理员|登录|windows 安全",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);
    static readonly Regex SystemApp = new Regex(
        @"^(cmd|powershell(_ise)?|pwsh|conhost|openconsole|windowsterminal|mmc|regedit|taskmgr|lsass|consent|logonui|credentialuibroker|securityhealthsystray|sechealthui|systemsettings|shellExperienceHost|startmenuexperiencehost|lockapp|mstsc|runas|ssh|putty|wsl|bash|wezterm|mintty|wt|opencot-desktop|OpenCoT Agent)$",
        RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);
    static readonly Regex Controls = new Regex(@"[\x00-\x1f\u202a-\u202e\u2066-\u2069]");
    static Snapshot Last;
    static bool TestMode, UnsafeInput;
    static IntPtr TestWindow;
    static Forms.Form Fixture;

    sealed class Failure : Exception
    {
        internal Failure(string reason) : base(reason) {}
    }
    static void Require(bool ok, string error = "操作参数无效或目标已变化，请重新预览。")
    {
        if (!ok) throw new Failure(error);
    }
    static string Id() { return Guid.NewGuid().ToString("N"); }
    static object Field(Map o, string name)
    {
        object value;
        Require(o != null && o.TryGetValue(name, out value));
        return o[name];
    }
    static string Str(Map o, string name, int max = 150)
    {
        string s = Field(o, name) as string;
        Require(!String.IsNullOrEmpty(s) && s.Length <= max && !Controls.IsMatch(s));
        return s;
    }
    static int Int(Map o, string name, int min, int max)
    {
        object v = Field(o, name);
        Require(v is int && (int)v >= min && (int)v <= max);
        return (int)v;
    }
    static string Text(Map o)
    {
        string s = Field(o, "text") as string;
        Require(!String.IsNullOrEmpty(s) && s.Length <= MaxText &&
            !Regex.IsMatch(s, @"[\x00-\x08\x0b-\x1f\u202a-\u202e\u2066-\u2069]"));
        Utf8.GetByteCount(s);
        return s;
    }
    static string Display(string s)
    {
        s = Controls.Replace(s ?? "", " ");
        if (s.Length <= 160) return s;
        return s.Substring(0, Char.IsHighSurrogate(s[159]) ? 159 : 160);
    }
    static string Hash(byte[] bytes)
    {
        using (SHA256 h = SHA256.Create())
            return BitConverter.ToString(h.ComputeHash(bytes)).Replace("-", "").ToLowerInvariant();
    }
    static string HashObject(object v) { return Hash(Utf8.GetBytes(Json.Serialize(v))); }

    [StructLayout(LayoutKind.Sequential)]
    struct Box
    {
        internal int Left, Top, Right, Bottom;
        internal int Width { get { return Right - Left; } }
        internal int Height { get { return Bottom - Top; } }
    }
    [StructLayout(LayoutKind.Sequential)]
    struct GuiInfo
    {
        internal uint Size, Flags;
        internal IntPtr Active, Focus, Capture, Menu, Move, Caret;
        internal Box CaretBounds;
    }
    delegate bool EnumCallback(IntPtr hwnd, IntPtr param);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumCallback callback, IntPtr param);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr h);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr h, uint flags);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool GetGUIThreadInfo(uint thread, ref GuiInfo info);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder text, int max);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder text, int max);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out int pid);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h, out Box area);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr h, ref Point p);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point p);
    [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr awareness);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint options);
    [DllImport("user32.dll")] static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint mask);
    [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll")] static extern IntPtr GetThreadDesktop(uint thread);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern bool GetUserObjectInformation(IntPtr h, int index, StringBuilder text, int size, out int used);
    [DllImport("user32.dll")] static extern bool SystemParametersInfo(uint action, uint param, out int value, uint change);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int attr, out int value, int bytes);
    [DllImport("shcore.dll")] static extern int GetDpiForMonitor(IntPtr monitor, int type, out uint dx, out uint dy);
    [DllImport("user32.dll")] static extern IntPtr MonitorFromPoint(Point p, uint flags);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32.dll")] static extern bool ProcessIdToSessionId(int pid, out int session);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")] static extern bool GetProcessTimes(IntPtr h, out long created, out long exited, out long kernel, out long user);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode)]
    static extern bool QueryFullProcessImageName(IntPtr h, int flags, StringBuilder name, ref int length);
    [DllImport("advapi32.dll")] static extern bool OpenProcessToken(IntPtr h, uint access, out IntPtr token);
    [DllImport("advapi32.dll")] static extern bool GetTokenInformation(IntPtr token, int cls, out int value, int size, out int used);
    [DllImport("advapi32.dll")] static extern bool GetTokenInformation(IntPtr token, int cls, IntPtr buffer, int size, out int used);
    [DllImport("advapi32.dll", CharSet=CharSet.Unicode)] static extern bool LookupPrivilegeValue(string system, string privilege, out long luid);
    [DllImport("wtsapi32.dll")] static extern bool WTSQuerySessionInformation(IntPtr server, int session, int info, out IntPtr data, out int size);
    [DllImport("wtsapi32.dll")] static extern void WTSFreeMemory(IntPtr data);

    static bool DefaultDesktop(IntPtr handle)
    {
        var value = new StringBuilder(128);
        int length;
        return handle != IntPtr.Zero && GetUserObjectInformation(handle, 2, value, 256, out length) &&
            String.Equals(value.ToString(), "Default", StringComparison.OrdinalIgnoreCase);
    }
    static bool Available()
    {
        int saver, size;
        IntPtr data;
        if (UnsafeInput || Session == 0 || !Environment.UserInteractive ||
            !SystemParametersInfo(0x72, 0, out saver, 0) || saver != 0 ||
            !DefaultDesktop(GetThreadDesktop(GetCurrentThreadId())) ||
            !WTSQuerySessionInformation(IntPtr.Zero, Session, 8, out data, out size)) return false;
        try { if (size < 4 || Marshal.ReadInt32(data) != 0) return false; } // WTSActive
        finally { WTSFreeMemory(data); }
        IntPtr input = OpenInputDesktop(0, false, 1);
        if (input == IntPtr.Zero) return false;
        try { return DefaultDesktop(input); }
        finally { CloseDesktop(input); }
    }
    static void Desktop()
    {
        if (Available()) return;
        Last = null;
        Windows.Clear();
        throw new Failure("请确认 Windows 已解锁且处于活动桌面，或重启本机控制器。");
    }

    sealed class Target
    {
        internal string Root, App, Title, Class;
        internal long Birth;
        internal int Pid;
        internal IntPtr Hwnd;
        internal uint Thread;
        internal Rectangle Area;
        internal bool SameWindow(Target b)
        {
            return b != null && Hwnd == b.Hwnd && Pid == b.Pid && Birth == b.Birth &&
                Thread == b.Thread && App == b.App && Class == b.Class;
        }
        internal bool SameFrame(Target b)
        {
            return SameWindow(b) && Title == b.Title && Area == b.Area;
        }
    }
    // With UAC off, a CreateRestrictedToken child can still report the
    // parent's elevation flag. Accept only the strict filtered desktop token
    // on BOTH sides: exact Medium, no enabled Administrators membership, no
    // UIAccess and no privilege beyond directory traversal. Fail closed.
    static bool FilteredUser(WindowsIdentity identity)
    {
        IntPtr token = identity.Token;
        int n, restricted, ui;
        // Query enabled groups only. Do not request TOKEN_DUPLICATE on the
        // target process (WindowsPrincipal.IsInRole would require it).
        if (identity.Groups == null || identity.Groups.Contains(new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid,null)) ||
            !GetTokenInformation(token,21,out restricted,4,out n) || restricted != 1 ||
            !GetTokenInformation(token,26,out ui,4,out n) || ui != 0) return false;
        IntPtr p = Marshal.AllocHGlobal(128);
        try
        {
            long traverse;
            return GetTokenInformation(token,25,p,128,out n) &&
                new SecurityIdentifier(Marshal.ReadIntPtr(p)).Value == "S-1-16-8192" &&
                GetTokenInformation(token,3,p,128,out n) && n >= 16 && Marshal.ReadInt32(p) == 1 &&
                LookupPrivilegeValue(null,"SeChangeNotifyPrivilege",out traverse) && Marshal.ReadInt64(p,4) == traverse;
        }
        finally { Marshal.FreeHGlobal(p); }
    }
    static bool OrdinaryUser(IntPtr process)
    {
        IntPtr token;
        if (!OpenProcessToken(process, 8, out token)) return false;
        try
        {
            int elevated, uiAccess, n;
            if (!GetTokenInformation(token, 20, out elevated, 4, out n) ||
                !GetTokenInformation(token, 26, out uiAccess, 4, out n) || uiAccess != 0) return false;
            using (var owner = new WindowsIdentity(token))
            {
                if (UserSid != owner.User.Value) return false;
                if (elevated == 0 || TestMode) return true;
                using (var self = WindowsIdentity.GetCurrent()) return FilteredUser(self) && FilteredUser(owner);
            }
        }
        finally { CloseHandle(token); }
    }
    static Target Inspect(IntPtr h, int wanted)
    {
        int pid, session, cloaked;
        uint thread = GetWindowThreadProcessId(h, out pid);
        if (thread == 0 || pid <= 0 || (wanted > 0 && wanted != pid) ||
            (TestMode && (h != TestWindow || pid != ThisPid)) ||
            !ProcessIdToSessionId(pid, out session) || Session != session ||
            !IsWindowVisible(h) || !IsWindowEnabled(h) || IsIconic(h) || GetAncestor(h, 2) != h ||
            DwmGetWindowAttribute(h, 14, out cloaked, 4) != 0 || cloaked != 0) return null;
        IntPtr proc = OpenProcess(0x1000, false, pid);
        if (proc == IntPtr.Zero) return null;
        string app;
        long birth, unused;
        try
        {
            if (!OrdinaryUser(proc)) return null;
            var path = new StringBuilder(1024);
            int n = path.Capacity;
            if (!QueryFullProcessImageName(proc, 0, path, ref n) ||
                !GetProcessTimes(proc, out birth, out unused, out unused, out unused)) return null;
            app = TestMode ? "OpenCoT-Fixture" : Path.GetFileNameWithoutExtension(path.ToString());
            if (SystemApp.IsMatch(app)) return null;
        }
        finally { CloseHandle(proc); }
        var cls = new StringBuilder(512);
        var title = new StringBuilder(2048);
        if (GetClassName(h, cls, cls.Capacity) == 0 ||
            Regex.IsMatch(cls.ToString(), @"^(Progman|WorkerW|Shell_TrayWnd|Shell_SecondaryTrayWnd|ConsoleWindowClass|Windows.UI.Core.CoreWindow|#32770)$") ||
            GetWindowText(h, title, title.Capacity) == 0 || title.Length == title.Capacity - 1 ||
            Sensitive.IsMatch(app + " " + title.ToString())) return null;
        Box client;
        Point point = new Point();
        if (!GetClientRect(h, out client) || !ClientToScreen(h, ref point) ||
            client.Width < 4 || client.Height < 4 || client.Width > 16384 || client.Height > 16384) return null;
        var area = new Rectangle(point, new Size(client.Width, client.Height));
        if (!Forms.SystemInformation.VirtualScreen.IntersectsWith(area)) return null;
        return new Target { Hwnd=h, Thread=thread, Birth=birth, Pid=pid, Class=cls.ToString(),
            App=app, Title=title.ToString(), Area=area };
    }
    static object Monitor(Forms.Screen screen)
    {
        Rectangle b = screen.Bounds;
        uint x,y;
        int hr = GetDpiForMonitor(MonitorFromPoint(b.Location, 0), 0, out x, out y);
        return new { id = screen.DeviceName, primary = screen.Primary, scale = hr == 0 ? x / 96.0 : 1.0,
            bounds = new { x=b.X, y=b.Y, width=b.Width, height=b.Height } };
    }
    static object ListWindows(int pid)
    {
        Desktop();
        var current = new Dictionary<IntPtr, Target>();
        EnumCallback collect = delegate(IntPtr h, IntPtr ignored) {
            try
            {
                Target item = Inspect(h, pid), old;
                if (item != null)
                {
                    item.Root = Windows.TryGetValue(h, out old) && item.SameWindow(old) ? old.Root : Id();
                    current[h] = item;
                }
            }
            catch { /* an inaccessible or disappearing window is never eligible */ }
            return current.Count < 128;
        };
        if (TestMode) collect(TestWindow, IntPtr.Zero);
        else EnumWindows(collect, IntPtr.Zero);
        if (pid == 0) Windows.Clear();
        else foreach (var key in Windows.Keys.Where(h=>Windows[h].Pid==pid).ToArray()) Windows.Remove(key);
        if (Windows.Count + current.Count > 512) Windows.Clear();
        foreach (var entry in current) Windows[entry.Key] = entry.Value;
        return new {
            windows = current.Values.Select(t=>new { id=t.Root, app=Display(t.App), title=Display(t.Title),
                pid=t.Pid, focused=GetForegroundWindow()==t.Hwnd, lanes=new[]{"semantic","visual"} }).ToArray(),
            displays = Forms.Screen.AllScreens.Select(Monitor).ToArray()
        };
    }

    sealed class Receipt
    {
        internal string RequestHash, Status;
    }
    sealed class Snapshot
    {
        internal Target Window;
        internal string State = Id();
        internal string Lane, Hash, Png, Focus;
        internal long Created;
        internal List<Node> Nodes = new List<Node>();
        internal int Inspected;
    }
    sealed class Node
    {
        internal string Reference = Id();
        internal string Role, Name, Value, Fingerprint;
        internal bool Focused;
        internal AutomationElement Element;
        internal List<string> Actions = new List<string>();
        internal object Export()
        {
            return new { @ref=Reference, role=Role, name=Name, value=Value, focused=Focused, actions=Actions };
        }
    }
    // Check the entire selected tree for password fields even if they would fall
    // beyond the model-facing outline. Do not read their Name, Text or Value.
    static void CheckTree(Target t, AutomationElement root)
    {
        Require(root.Current.ProcessId == t.Pid && root.Current.NativeWindowHandle == t.Hwnd.ToInt32());
        Require(!root.Current.IsPassword && root.FindFirst(TreeScope.Descendants,
            new PropertyCondition(AutomationElement.IsPasswordProperty,true)) == null,
            "窗口中有受保护控件，已停止观察。");
    }
    static void CheckElement(Target t, AutomationElement node)
    {
        Require(node.Current.ProcessId == t.Pid && !node.Current.IsOffscreen && !node.Current.IsPassword);
        int handle = node.Current.NativeWindowHandle;
        if (handle != 0) Require(GetAncestor(new IntPtr(handle), 2)==t.Hwnd);
    }
    static void ReadControls(Snapshot snapshot, AutomationElement parent, int depth)
    {
        if (depth > 16 || snapshot.Nodes.Count >= MaxNodes) return;
        var walker = TreeWalker.ControlViewWalker;
        for (var item=walker.GetFirstChild(parent); item!=null && snapshot.Nodes.Count < MaxNodes;
            item=walker.GetNextSibling(item))
        {
            Require(++snapshot.Inspected <= 1200,"窗口控件过多，请选择较小的工作区。");
            if (item.Current.IsOffscreen || item.Current.ProcessId != snapshot.Window.Pid || item.Current.IsPassword) continue;
            CheckElement(snapshot.Window,item);
            string role = item.Current.ControlType.ProgrammaticName.Replace("ControlType.","");
            if (role=="TitleBar") continue;
            string name = item.Current.Name ?? "", value = "";
            if (Sensitive.IsMatch(name)) continue;
            var node = new Node { Role=role, Name=Display(name), Focused=item.Current.HasKeyboardFocus, Element=item };
            object pattern;
            bool canWrite=false;
            if (item.TryGetCurrentPattern(ValuePattern.Pattern,out pattern))
            {
                var v=(ValuePattern)pattern;
                canWrite=!v.Current.IsReadOnly;
                value=v.Current.Value ?? "";
            }
            else if ((role=="Document" || role=="Edit") && item.TryGetCurrentPattern(TextPattern.Pattern,out pattern))
            {
                value=((TextPattern)pattern).DocumentRange.GetText(65537) ?? "";
                Require(value.Length<=65536,"文档过长，请选择较小的文本区域。");
            }
            node.Value=Display(value);
            if (item.Current.IsEnabled)
            {
                if (item.Current.IsKeyboardFocusable) node.Actions.Add("focus");
                if (canWrite) node.Actions.Add("set_text");
                if (item.TryGetCurrentPattern(InvokePattern.Pattern,out pattern)) node.Actions.Add("invoke");
                else if (item.TryGetCurrentPattern(TogglePattern.Pattern,out pattern)) node.Actions.Add("press");
                if (item.TryGetCurrentPattern(SelectionItemPattern.Pattern,out pattern)) node.Actions.Add("select");
                if (item.TryGetCurrentPattern(ExpandCollapsePattern.Pattern,out pattern))
                {
                    var state=((ExpandCollapsePattern)pattern).Current.ExpandCollapseState;
                    if (state==ExpandCollapseState.Expanded) node.Actions.Add("collapse");
                    if (state==ExpandCollapseState.Collapsed) node.Actions.Add("expand");
                }
            }
            var rect=item.Current.BoundingRectangle;
            // A preview is truncated for display only. Hash the full values and
            // stable UIA IDs, never the random single-observation references.
            node.Fingerprint=HashObject(new { role, depth, runtime=item.GetRuntimeId(),
                name=Hash(Utf8.GetBytes(name)), value=Hash(Utf8.GetBytes(value)), node.Focused,
                node.Actions, bounds=rect.IsEmpty ? null : new[]{rect.X,rect.Y,rect.Width,rect.Height} });
            snapshot.Nodes.Add(node);
            ReadControls(snapshot,item,depth+1);
        }
    }
    static string FocusSignature(Target t)
    {
        if (GetForegroundWindow()!=t.Hwnd) return "";
        var info = new GuiInfo { Size=(uint)Marshal.SizeOf(typeof(GuiInfo)) };
        Require(GetGUIThreadInfo(t.Thread,ref info) && info.Active==t.Hwnd &&
                info.Menu==IntPtr.Zero && info.Move==IntPtr.Zero && info.Capture==IntPtr.Zero);
        var current=AutomationElement.FocusedElement;
        Require(current!=null);
        CheckElement(t,current);
        if (info.Focus!=IntPtr.Zero) Require(GetAncestor(info.Focus,2)==t.Hwnd);
        return HashObject(new { handle=info.Focus.ToInt64(), focus=current.GetRuntimeId() });
    }
    static void Image(Snapshot s)
    {
        var t=s.Window;
        int w=t.Area.Width, h=t.Area.Height;
        Require((long)w*h<=MaxPixels, "窗口像素过多，请缩小窗口。");
        s.Focus=FocusSignature(t);
        // Ask the selected application to paint its client area. Never fall
        // back to copying desktop pixels: another window may obscure the target.
        using (var bmp = new Bitmap(w,h,PixelFormat.Format24bppRgb))
        using (var bytes = new MemoryStream())
        {
            using (var graphics = Graphics.FromImage(bmp))
            {
                IntPtr dc = graphics.GetHdc();
                try { Require(PrintWindow(t.Hwnd, dc, 3), "无法获取此窗口的客户区。"); }
                finally { graphics.ReleaseHdc(dc); }
            }
            bool painted = false;
            for (int y=0; y<h && !painted; y+=Math.Max(1,h/32))
            for (int x=0; x<w; x+=Math.Max(1,w/32))
                if ((bmp.GetPixel(x,y).ToArgb() & 0xffffff)!=0) { painted=true; break; }
            Require(painted, "截图为空，请改用可访问性控件或手动接管。");
            bmp.Save(bytes,ImageFormat.Png);
            Require(bytes.Length<=4194304,"截图超过 4 MiB，请缩小窗口或改用控件模式。");
            byte[] png=bytes.ToArray();
            s.Hash=Hash(png);
            s.Png=Convert.ToBase64String(png);
        }
        Require(s.Focus==FocusSignature(t));
    }
    static void Recheck(Target t)
    {
        Desktop();
        Target known;
        Require(Windows.TryGetValue(t.Hwnd,out known) && known.Root==t.Root &&
            t.SameFrame(Inspect(t.Hwnd,t.Pid)), "窗口已关闭、移动或变化，请重新选择。");
    }
    static Snapshot Capture(Target t, string lane)
    {
        Recheck(t);
        var root=AutomationElement.FromHandle(t.Hwnd);
        CheckTree(t,root);
        var s = new Snapshot { Window=t, Lane=lane };
        if (lane=="semantic")
        {
            ReadControls(s,root,0);
            s.Hash=HashObject(new { t.Root, t.Title, t.Area.X, t.Area.Y, t.Area.Width, t.Area.Height,
                controls=s.Nodes.Select(n=>n.Fingerprint).ToArray() });
        }
        else
        {
            Require(lane=="visual");
            Image(s);
            CheckTree(t,root);
        }
        Recheck(t);
        s.Created=Clock.ElapsedMilliseconds;
        return s;
    }
    static object Observe(string root,string lane)
    {
        Last = null;
        Target t=Windows.Values.SingleOrDefault(v=>v.Root==root);
        Require(t!=null);
        var snap=Capture(t,lane);
        Last=snap;
        if (lane=="visual")
            return new { root, lane, state=snap.State, sha256=snap.Hash, png=snap.Png,
                width=t.Area.Width, height=t.Area.Height };
        return new { root, lane, state=snap.State, sha256=snap.Hash,
            controls=snap.Nodes.Select(n=>n.Export()).ToArray() };
    }

    static Action Semantic(Snapshot before, Snapshot after, string kind, Map action)
    {
        string reference = Str(Field(action,"target") as Map,"ref");
        int index=before.Nodes.FindIndex(n=>n.Reference==reference);
        Require(index>=0 && index<after.Nodes.Count);
        Node node=after.Nodes[index];
        Require(node.Actions.Contains(kind) && node.Fingerprint==before.Nodes[index].Fingerprint);
        AutomationElement element=node.Element;
        CheckElement(after.Window,element);
        switch (kind)
        {
            case "focus": return element.SetFocus;
            case "set_text":
                string value=Text(action);
                var writer=(ValuePattern)element.GetCurrentPattern(ValuePattern.Pattern);
                return delegate { writer.SetValue(value); };
            case "invoke": return ((InvokePattern)element.GetCurrentPattern(InvokePattern.Pattern)).Invoke;
            case "press": return ((TogglePattern)element.GetCurrentPattern(TogglePattern.Pattern)).Toggle;
            case "select": return ((SelectionItemPattern)element.GetCurrentPattern(SelectionItemPattern.Pattern)).Select;
            case "expand": return ((ExpandCollapsePattern)element.GetCurrentPattern(ExpandCollapsePattern.Pattern)).Expand;
            case "collapse": return ((ExpandCollapsePattern)element.GetCurrentPattern(ExpandCollapsePattern.Pattern)).Collapse;
            default: throw new Failure("未授权的控件操作。");
        }
    }

    // INPUT has an eight-byte aligned union in x64. No keyboard hooks, clipboard
    // reads, synthetic commands, or arbitrary key codes are supported.
    [StructLayout(LayoutKind.Explicit,Size=40)]
    struct Input
    {
        [FieldOffset(0)] internal uint Type;
        [FieldOffset(8)] internal ushort Key;
        [FieldOffset(10)] internal ushort Scan;
        [FieldOffset(12)] internal uint KeyFlags;
        [FieldOffset(16)] internal int Delta;
        [FieldOffset(20)] internal uint MouseFlags;
    }
    [DllImport("user32.dll", SetLastError=true)] static extern uint SendInput(uint count, Input[] input, int size);
    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] static extern bool GetCursorPos(out Point point);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    static readonly Dictionary<string,ushort> Keys = new Dictionary<string,ushort> {
        {"enter",13},{"tab",9},{"esc",27},{"backspace",8},{"left",37},{"right",39},{"up",38},{"down",40},
        {"home",36},{"end",35},{"space",32},{"ctrl",17},{"shift",16}
    };
    static readonly string[] AllowedHotkeys = {
        "ctrl+a","ctrl+c","ctrl+s","ctrl+shift+s","ctrl+z","ctrl+y","ctrl+f","ctrl+b","ctrl+i","shift+tab"
    };
    static void IdleInput()
    {
        // Do not combine an approved event with a key/button already held.
        foreach (int key in new int[]{1,2,4,5,6,16,17,18,91,92,27}) Require(GetAsyncKeyState(key)>=0);
    }
    static void Focused(Snapshot s)
    {
        Recheck(s.Window);
        IdleInput();
        Require(!String.IsNullOrEmpty(s.Focus) && FocusSignature(s.Window)==s.Focus);
    }
    static bool Submit(Input input)
    {
        return SendInput(1,new[]{input},Marshal.SizeOf(typeof(Input)))==1;
    }
    static Input Up(Input press)
    {
        press.KeyFlags |= 2;
        return press;
    }
    static void Stroke(Input[] down)
    {
        // Insert a complete chord in a single operation. Release only those
        // keys that were actually inserted if the OS accepts a partial batch.
        var events=down.Concat(down.Reverse().Select(Up)).ToArray();
        int sent=(int)SendInput((uint)events.Length,events,Marshal.SizeOf(typeof(Input)));
        if (sent==events.Length) return;
        for (int i=Math.Min(sent,events.Length-sent)-1; i>=0; i--)
            if (!Submit(Up(down[i]))) UnsafeInput=true;
        throw new Failure("输入未完成，请检查实际状态。");
    }
    static Input NamedKey(string name)
    {
        ushort code;
        if (!Keys.TryGetValue(name,out code))
        {
            Require(name.Length==1 && name[0]>='a' && name[0]<='z');
            code=Char.ToUpperInvariant(name[0]);
        }
        return new Input { Type=1, Key=code, KeyFlags=(code>=35 && code<=40) ? 1u : 0u };
    }
    static Action Keyboard(Snapshot s, string kind, Map action)
    {
        Require(Object.Equals(Field(Field(action,"target") as Map,"focused"),true));
        if (kind=="type_text")
        {
            string text=Text(action);
            return delegate {
                var bytes=new List<Input>(64);
                for (int i=0; i<text.Length; i++)
                {
                    var e = new Input { Type=1, Scan=text[i], KeyFlags=4 };
                    bytes.Add(e);
                    bytes.Add(Up(e));
                    if (i+1<text.Length && (bytes.Count<64 || Char.IsHighSurrogate(text[i]))) continue;
                    Focused(s);
                    Require(Clock.ElapsedMilliseconds-s.Created<6000);
                    var batch=bytes.ToArray();
                    int sent=(int)SendInput((uint)batch.Length,batch,Marshal.SizeOf(typeof(Input)));
                    if (sent!=batch.Length)
                    {
                        if (sent%2==1 && !Submit(batch[sent])) UnsafeInput=true;
                        throw new Failure("文字输入未完成，请检查实际状态。");
                    }
                    bytes.Clear();
                }
            };
        }
        string[] keys;
        if (kind=="key_press")
        {
            string key = Str(action,"key");
            Require(Keys.ContainsKey(key) && key!="ctrl" && key!="shift");
            keys=new[]{key};
        }
        else
        {
            Require(kind=="hotkey");
            var parts=Field(action,"keys") as object[];
            Require(parts!=null && parts.Length>=2 && parts.Length<=3 && parts.All(p=>p is string && !((string)p).Contains("+")));
            keys=parts.Cast<string>().ToArray();
            Require(AllowedHotkeys.Contains(String.Join("+",keys)));
        }
        var chord=keys.Select(NamedKey).ToArray();
        return delegate { Focused(s); Stroke(chord); };
    }
    static Point Location(Target t, Map action, string name)
    {
        var p = Field(Field(action,name) as Map,"point") as Map;
        Require(Str(p,"space")=="capture_px");
        return new Point(t.Area.X + Int(p,"x",0,t.Area.Width-1), t.Area.Y + Int(p,"y",0,t.Area.Height-1));
    }
    static void Hit(Target t, Point p)
    {
        Require(t.Area.Contains(p) && GetForegroundWindow()==t.Hwnd &&
            GetAncestor(WindowFromPoint(p),2)==t.Hwnd && Forms.Screen.FromPoint(p).Bounds.Contains(p),
            "坐标已超出窗口、被遮挡或焦点已变化。");
    }
    static void Move(Target t, Point p)
    {
        Point cursor;
        Hit(t,p);
        Require(SetCursorPos(p.X,p.Y) && GetCursorPos(out cursor) && cursor==p);
        Hit(t,p);
    }
    static void At(Target t,Point p)
    {
        Point current;
        Require(GetCursorPos(out current) && current==p);
        Hit(t,p);
    }
    static void ReleaseButton()
    {
        if (!Submit(new Input { MouseFlags=4 })) // MOUSEEVENTF_LEFTUP
        {
            UnsafeInput=true;
            throw new Failure("按键清理未完成，请手动接管。");
        }
    }
    static Action Pointer(Snapshot s, string kind, Map action)
    {
        Target t=s.Window;
        Point p=Location(t,action,kind=="drag"?"from":"target");
        Hit(t,p);
        if (kind=="scroll")
        {
            string direction=Str(action,"direction");
            Require(direction=="up" || direction=="down" || direction=="left" || direction=="right");
            int delta=(direction=="down" || direction=="left" ? -120 : 120)*Int(action,"amount",1,10);
            uint scroll=(direction=="left" || direction=="right") ? 0x1000u : 0x800u;
            return delegate {
                Move(t,p);
                Focused(s);
                At(t,p);
                Require(Submit(new Input { MouseFlags=scroll,Delta=delta }));
            };
        }
        Require(Str(action,"button")=="left");
        if (kind=="click")
        {
            int count=Int(action,"count",1,2);
            return delegate {
                Move(t,p);
                for (int i=0; i<count; i++)
                {
                    if (i==0) Focused(s);
                    else { Recheck(t); IdleInput(); }
                    At(t,p);
                    var click=new[]{new Input { MouseFlags=2 },new Input { MouseFlags=4 }};
                    uint sent=SendInput(2,click,Marshal.SizeOf(typeof(Input)));
                    if (sent==1) ReleaseButton();
                    Require(sent==2);
                }
            };
        }
        Require(kind=="drag" && Int(action,"duration_ms",600,600)==600);
        Point dest=Location(t,action,"to");
        var steps=Enumerable.Range(1,30).Select(i=>new Point(p.X+(dest.X-p.X)*i/30,p.Y+(dest.Y-p.Y)*i/30)).ToArray();
        foreach (var step in steps) Hit(t,step);
        return delegate {
            Move(t,p);
            Focused(s);
            At(t,p);
            Require(Submit(new Input { MouseFlags=2 }));
            try
            {
                Point last=p;
                foreach (var step in steps)
                {
                    Thread.Sleep(20);
                    Require(GetAsyncKeyState(27)>=0 && Clock.ElapsedMilliseconds-s.Created<6000);
                    Recheck(t);
                    At(t,last);
                    Move(t,step);
                    last=step;
                }
            }
            finally { ReleaseButton(); }
        };
    }
    static string Act(Map cmd)
    {
        string key=Str(cmd,"key"), state=Str(cmd,"state");
        var action=Field(cmd,"action") as Map;
        string kind=Str(action,"action");
        string hash=HashObject(new { state, action });
        Receipt receipt;
        if (Receipts.TryGetValue(key,out receipt))
            return receipt.RequestHash==hash ? receipt.Status : "refused";
        // Keep replay protection for the full helper lifetime, with a hard cap.
        if (Receipts.Count>=4096) return "refused";
        receipt = new Receipt { RequestHash=hash, Status="refused" };
        Receipts.Add(key,receipt);
        Snapshot before=Last;
        Last=null;
        try
        {
            Require(before!=null && before.State==state && Clock.ElapsedMilliseconds-before.Created < 120000);
            long start=Clock.ElapsedMilliseconds;
            Snapshot after=Capture(before.Window,before.Lane);
            Require(after.Hash==before.Hash);
            Action run;
            if (before.Lane=="semantic") run=Semantic(before,after,kind,action);
            else
            {
                Require(before.Focus==after.Focus);
                Focused(after);
                run=(kind=="click" || kind=="scroll" || kind=="drag") ?
                    Pointer(after,kind,action) : Keyboard(after,kind,action);
            }
            Recheck(after.Window);
            Require(Clock.ElapsedMilliseconds-start<6000 && Clock.ElapsedMilliseconds-before.Created<120000);
            receipt.Status="uncertain";
            run();
            receipt.Status="dispatched";
        }
        catch { /* only a failure before dispatch is known not to have acted */ }
        return receipt.Status;
    }

    static object Execute(Map command)
    {
        string op = Str(command, "op");
        if (op == "health")
        {
            bool ready = Available();
            if (!ready) { Last = null; Windows.Clear(); }
            return new { ready };
        }
        if (op == "windows") return ListWindows(command.ContainsKey("pid") ? Int(command, "pid", 1, Int32.MaxValue) : 0);
        if (op == "observe") return Observe(Str(command, "root"), Str(command, "lane"));
        if (op == "act") return new { status = Act(command) };
        throw new Failure("不支持的本机操作。");
    }
    // Only for the opt-in integration test. On this path the helper can enumerate,
    // observe and interact only with this process's one dedicated fixture form.
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr h, int show);
    static void StartFixture()
    {
        var shown = new ManualResetEventSlim(false);
        var thread = new Thread(delegate() {
            using (var win = new Forms.Form { Text="OpenCoT controller fixture", StartPosition=Forms.FormStartPosition.CenterScreen,
                ClientSize=new Size(460,200), FormBorderStyle=Forms.FormBorderStyle.FixedDialog, AutoScaleMode=Forms.AutoScaleMode.None })
            {
                var input = new Forms.TextBox { Name="note", AccessibleName="Note", Bounds=new Rectangle(28,25,385,30), Text="demo" };
                var button = new Forms.Button { Name="check", AccessibleName="Check", Text="Check", Bounds=new Rectangle(28,74,130,40) };
                int clicks=0;
                button.Click += delegate { input.Text="ok " + (++clicks); };
                var delay = new Forms.Button { Text="Change after 1s", AccessibleName="Change", Bounds=new Rectangle(170,74,130,40) };
                var protect = new Forms.Button { Text="Protect", AccessibleName="Protect", Bounds=new Rectangle(312,74,100,40) };
                var timer = new Forms.Timer { Interval=1000 };
                timer.Tick += delegate { timer.Stop(); input.Text="fixture changed"; };
                delay.Click += delegate { timer.Start(); };
                protect.Click += delegate { input.UseSystemPasswordChar=true; };
                win.FormClosed += delegate { timer.Dispose(); };
                win.Controls.Add(input);
                win.Controls.Add(delay);
                win.Controls.Add(protect);
                win.Controls.Add(button);
                win.Shown += delegate {
                    Fixture = win;
                    TestWindow = win.Handle;
                    ShowWindow(TestWindow, 5);
                    win.Activate();
                    input.Focus();
                    shown.Set();
                };
                Forms.Application.Run(win);
            }
        });
        thread.IsBackground = true;
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        Require(shown.Wait(6000));
    }
    [MTAThread]
    static int Main(string[] args)
    {
        if (!Console.IsInputRedirected || !Console.IsOutputRedirected) return 2;
        TestMode = args.Length == 1 && args[0] == "--test-window";
        if (args.Length != 0 && !TestMode) return 2;
        try
        {
            // Fail closed on an unsupported OS rather than mixing DPI coordinate systems.
            if (!SetProcessDpiAwarenessContext(new IntPtr(-4))) return 3; // PER_MONITOR_AWARE_V2
            if (TestMode && Available()) StartFixture();
            using (var input = new StreamReader(Console.OpenStandardInput(), Utf8, false))
            using (var output = new StreamWriter(Console.OpenStandardOutput(), Utf8) { AutoFlush=true, NewLine="\n" })
            {
                string line;
                while ((line=input.ReadLine())!=null)
                {
                    object id=null;
                    string reply;
                    try
                    {
                        Require(Utf8.GetByteCount(line) <= 65536);
                        var cmd = Json.DeserializeObject(line) as Map;
                        id = Field(cmd,"id");
                        Require((id is int && (int)id > 0) || (id is string && Str(cmd,"id").Length > 0));
                        reply=Json.Serialize(new { id, ok=true, data=Execute(cmd) });
                    }
                    catch (Exception ex)
                    {
                        Last=null;
                        reply=Json.Serialize(new { id, ok=false, error=ex is Failure ? ex.Message : "本机控制器无法完成操作，请重新预览。" });
                    }
                    output.WriteLine(reply);
                }
            }
            return 0;
        }
        catch { return 1; }
        finally
        {
            if (Fixture != null && !Fixture.IsDisposed)
            {
                try { Fixture.Invoke(new Action(Fixture.Close)); } catch { }
            }
        }
    }
}

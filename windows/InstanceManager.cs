// SPDX-License-Identifier: MIT
using System;
using System.Drawing;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace OpenCoT {
    // Runs independently of every tray so the selected instance can also be
    // stopped and archived while the manager remains open.
    sealed class InstanceManager : Form {
        readonly ListView list = new ListView();
        readonly Panel active = new Panel();
        readonly Label selected = new Label(), state = new Label(), path = new Label(), note = new Label();
        readonly Button create, refresh, start, chat, pet, console, service, shortcut, startup, archive;
        readonly EventWaitHandle focus, quit;
        readonly System.Windows.Forms.Timer poll = new System.Windows.Forms.Timer { Interval = 400 };
        bool busy, closing;
        int countdown;
        static readonly Color ink = Color.FromArgb(29, 44, 64);
        static readonly Color subtle = Color.FromArgb(80, 99, 118);
        static readonly Color accent = Color.FromArgb(12, 114, 104);
        static readonly Color mist = Color.FromArgb(239, 245, 248);

        internal static int Open() {
            string key = Agent.ManagerChannel;
            using (var gate = new Mutex(false, key)) {
                bool owned;
                try { owned = gate.WaitOne(0); } catch (AbandonedMutexException) { owned = true; }
                if (!owned) { Agent.Signal("focus",key); return 0; }
                try { using (var manager = new InstanceManager()) Application.Run(manager); }
                finally { gate.ReleaseMutex(); }
            }
            return 0;
        }
        static Label TextAt(Control container, Label label, string text, Rectangle rect, Color color, int size) {
            label.SetBounds(rect.Left,rect.Top,rect.Width,rect.Height);
            label.Font = new Font("Microsoft YaHei UI",size, size >= 13 ? FontStyle.Bold : FontStyle.Regular);
            label.ForeColor = color;
            label.Text = text;
            label.UseMnemonic = false;
            label.AutoEllipsis = true;
            label.TextAlign = ContentAlignment.MiddleLeft;
            container.Controls.Add(label);
            return label;
        }
        internal static Button Add(Control container, string text, int x, int y, int width, bool primary, Action click) {
            var button = new Button {
                Text = text, Left = x, Top = y, Width = width, Height = 36,
                FlatStyle = FlatStyle.Flat, UseVisualStyleBackColor = false,
                BackColor = primary ? accent : mist, ForeColor = primary ? Color.White : ink,
                Cursor = Cursors.Hand, UseMnemonic = false
            };
            button.FlatAppearance.BorderSize = 0;
            button.Click += delegate { click(); };
            container.Controls.Add(button);
            return button;
        }

        internal InstanceManager() {
            focus = new EventWaitHandle(false,EventResetMode.AutoReset,Agent.ManagerChannel + "focus");
            quit = new EventWaitHandle(false,EventResetMode.AutoReset,Agent.ManagerChannel + "quit");
            SuspendLayout();
            Text = "OpenCoT Agent · 智能体管理中心";
            BackColor = Color.White;
            StartPosition = FormStartPosition.CenterScreen;
            Font = new Font("Microsoft YaHei UI", 9F);
            ClientSize = new Size(836, 498);
            FormBorderStyle = FormBorderStyle.FixedSingle;
            MaximizeBox = false;
            Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath);
            TextAt(this,new Label(),"智能体管理中心",new Rectangle(24,16,400,35),ink,16);
            TextAt(this,new Label(),"共用程序，每个智能体单独保存会话、记忆、任务和模型配置。",new Rectangle(24,55,556,26),subtle,9);
            refresh = Add(this,"刷新",600,23,72,false,()=>Reload(null,false));
            create = Add(this,"＋ 新建智能体",685,23,127,true,NewInstance);
            list.SetBounds(24,98,346,343);
            list.View = View.Details;
            list.MultiSelect = false;
            list.HideSelection = false;
            list.FullRowSelect = true;
            list.HeaderStyle = ColumnHeaderStyle.Nonclickable;
            list.BorderStyle = BorderStyle.FixedSingle;
            list.Font = new Font("Microsoft YaHei UI",10F);
            list.Columns.Add("智能体",188);
            list.Columns.Add("状态",128);
            list.SelectedIndexChanged += delegate { ShowSelection(); };
            list.DoubleClick += delegate { if (console.Enabled && active.Enabled) Launch("open"); };
            Controls.Add(list);

            active.SetBounds(388,98,424,343);
            active.BackColor = Color.FromArgb(248,250,251);
            Controls.Add(active);
            TextAt(active,selected,"请选择智能体",new Rectangle(20,14,264,36),ink,14);
            TextAt(active,state,"",new Rectangle(288,17,132,30),accent,9);
            TextAt(active,path,"",new Rectangle(20,48,376,50),subtle,9);
            chat = Add(active,"快捷聊天",20,112,118,true,()=>Launch("chat"));
            console = Add(active,"控制台",152,112,118,false,()=>Launch("open"));
            pet = Add(active,"显示 / 隐藏桌宠",284,112,120,false,()=>Launch("pet"));
            start = Add(active,"启动",20,162,118,false,()=>Launch(Current.state=="stopped"?"start":"stop"));
            service = Add(active,"管理系统服务",152,162,118,false,()=>Launch("manage-service"));
            archive = Add(active,"归档",284,162,120,false,Archive);
            TextAt(active,new Label(),"登录与快捷方式",new Rectangle(20,216,350,32),subtle,9);
            shortcut = Add(active,"创建快捷方式",20,260,184,false,DesktopLinks);
            startup = Add(active,"登录时启动",220,260,184,false,Login);
            TextAt(this,note,"正在读取实例列表…",new Rectangle(24,452,788,32),subtle,9);
            AutoScaleDimensions = new SizeF(96,96);
            AutoScaleMode = AutoScaleMode.Dpi;
            ResumeLayout(true);
            Shown += delegate { Reload(null,false); poll.Start(); };
            FormClosing += (s,e) => {
                if (busy && e.CloseReason == CloseReason.UserClosing) { closing = true; e.Cancel = true; }
            };
            poll.Tick += delegate {
                if (quit.WaitOne(0)) closing = true;
                if (closing && !busy) { Close(); return; }
                if (focus.WaitOne(0)) { WindowState = FormWindowState.Normal; Activate(); }
                if (!busy && --countdown <= 0 && Enabled) Reload(null,true);
            };
        }
        InstanceEntry Current {
            get { return list.SelectedItems.Count == 1 ? (InstanceEntry)list.SelectedItems[0].Tag : null; }
        }
        void ShowSelection() {
            var item = Current;
            active.Enabled = !busy && item != null;
            if (item == null) {
                selected.Text = "请选择智能体";
                state.Text = path.Text = "";
                return;
            }
            selected.Text = item.name;
            state.Text = (item.service ? "系统服务" : "本机") + " · " + item.StateLabel;
            path.Text = item.home;
            chat.Enabled = !item.archived && item.configured;
            pet.Enabled = console.Enabled = service.Enabled = startup.Enabled = !item.archived;
            start.Enabled = chat.Enabled && (item.state == "ready" || item.state == "stopped");
            start.Text = item.state == "stopped" ? "启动" : "停止";
            shortcut.Enabled = !item.primary && !item.archived;
            archive.Enabled = !item.primary && !item.service && (item.archived || item.state == "stopped");
            archive.Text = item.archived ? "恢复" : "归档";
            try {
                startup.Text = Shortcuts.LoginEnabled(item) ? "取消登录时启动" : "登录时启动";
                if (shortcut.Enabled) shortcut.Text = Shortcuts.Link(Shortcuts.Desktop,item,null) ?
                    "移除桌面图标" : "创建快捷方式";
                else shortcut.Text = "创建快捷方式";
            } catch {
                shortcut.Enabled = startup.Enabled = false;
                note.Text = "无法读取快捷方式，请检查当前用户的桌面目录和权限。";
                return;
            }
            note.Text = item.archived ? "已归档的智能体保留全部数据，可以恢复后继续使用。" :
                !item.configured ? "请先打开控制台配置模型，再启动智能体进行聊天。" :
                item.primary ? "默认智能体沿用原有数据目录。通过安装程序管理默认快捷方式。" :
                item.service ? "归档前请先移除该智能体的系统服务。" :
                "归档前请先停止智能体。关闭此窗口不会停止任何智能体。";
        }

        void ShowError(Exception ex) {
            string reason = ex.GetBaseException().Message;
            note.Text = reason;
            if (!closing) MessageBox.Show(this,reason,Text,MessageBoxButtons.OK,MessageBoxIcon.Warning);
        }
        void Busy(bool value) {
            busy = value;
            create.Enabled = refresh.Enabled = list.Enabled = !value;
            active.Enabled = !busy && Current != null;
        }
        async void Reload(string preferred, bool quiet) {
            if (busy) return;
            Busy(true);
            try {
                var items = await Task.Run(() => InstanceLauncher.List());
                if (IsDisposed) return;
                if (preferred == null && Current != null) preferred = Current.name;
                list.BeginUpdate();
                try {
                    list.Items.Clear();
                    foreach (var entry in items) {
                        var row = new ListViewItem(new []{entry.name,entry.StateLabel}) {
                            Tag = entry, ForeColor = entry.archived ? subtle : entry.state == "ready" ? accent : ink
                        };
                        list.Items.Add(row);
                        if (entry.name == preferred) row.Selected = true;
                    }
                } finally { list.EndUpdate(); }
                if (list.SelectedItems.Count == 0 && list.Items.Count > 0) list.Items[0].Selected = true;
                if (list.SelectedItems.Count == 1) list.SelectedItems[0].EnsureVisible();
                ShowSelection();
            } catch (Exception ex) {
                if (quiet) note.Text = "刷新失败，请检查目录权限后重试。";
                else ShowError(ex);
            } finally { Busy(false); countdown = 35; }
        }

        async void NewInstance() {
            if (busy) return;
            Busy(true);
            string name = null;
            try {
                using (var dialog = new Form { Text = "新建智能体", BackColor = Color.White, Font = Font,
                    ClientSize = new Size(454,371), StartPosition = FormStartPosition.CenterParent,
                    FormBorderStyle = FormBorderStyle.FixedDialog, MaximizeBox = false, MinimizeBox = false }) {
                    TextAt(dialog,new Label(),"智能体名称",new Rectangle(24,14,360,30),ink,10);
                    var input = new TextBox { Left = 24, Top = 52, Width = 406, MaxLength = 32, Font = new Font("Microsoft YaHei UI",11F) };
                    dialog.Controls.Add(input);
                    var preview = TextAt(dialog,new Label(),"",new Rectangle(24,82,406,56),subtle,9);
                    input.TextChanged += delegate { preview.Text = Agent.DataRoot + @"\instances\" + input.Text; };
                    input.Text = "小秘书";
                    input.SelectAll();
                    var desktop = new CheckBox { Text = "创建桌面快捷方式", Left = 24, Top = 144, Width = 210, Checked = true };
                    var petOption = new CheckBox { Text = "启用桌宠", Left = 253, Top = 144, Width = 170, Checked = true };
                    var login = new CheckBox { Text = "登录 Windows 后自动启动", Left = 24, Top = 184, Width = 350 };
                    dialog.Controls.AddRange(new Control[]{desktop, petOption, login});
                    string workspace=null;
                    var selected = TextAt(dialog,new Label(),"工作目录 · 使用实例默认目录",new Rectangle(24,225,272,60),subtle,9);
                    Add(dialog,"选择目录",312,225,118,false,()=>{
                        using (var picker=new FolderBrowserDialog { Description="选择新智能体的工作目录", ShowNewFolderButton=true }) {
                            if (picker.ShowDialog(dialog)==DialogResult.OK) {
                                workspace=picker.SelectedPath;
                                selected.Text=workspace;
                            }
                        }
                    });
                    dialog.CancelButton = Add(dialog,"取消",220,310,84,false,()=>dialog.DialogResult=DialogResult.Cancel);
                    dialog.AcceptButton = Add(dialog,"创建",318,310,112,true,()=>dialog.DialogResult=DialogResult.OK);
                    dialog.AutoScaleDimensions = new SizeF(96,96);
                    dialog.AutoScaleMode = AutoScaleMode.Dpi;
                    if (dialog.ShowDialog(this) != DialogResult.OK) return;
                    name = input.Text;
                    bool shortcutEnabled = desktop.Checked, enabled = petOption.Checked, loginEnabled = login.Checked;
                    note.Text = "正在创建智能体…";
                    await Task.Run(()=>InstanceLauncher.Create(name,shortcutEnabled,loginEnabled,enabled,workspace));
                    if (!closing) InstanceLauncher.Launch("open",name);
                }
            } catch (Exception e) { ShowError(e); }
            finally { Busy(false); if (!closing) Reload(name,false); }
        }

        void Login() {
            var item = Current;
            try { Shortcuts.SetLogin(item,!Shortcuts.LoginEnabled(item)); ShowSelection(); }
            catch (Exception e) { ShowError(e); }
        }
        void DesktopLinks() {
            var item = Current;
            try {
                if (Shortcuts.Link(Shortcuts.Desktop,item,null)) Shortcuts.Link(Shortcuts.Desktop,item,false);
                else Shortcuts.SetLinks(item,true);
                ShowSelection();
            } catch (Exception e) { ShowError(e); }
        }
        void Launch(string action) {
            try { InstanceLauncher.Launch(action,Current.name); countdown = 6; }
            catch (Exception e) { ShowError(e); }
        }
        async void Archive() {
            var item = Current;
            if (busy || item == null || item.primary) return;
            Busy(true);
            try {
                if (!item.archived && MessageBox.Show(this,"归档「" + item.name +
                    "」并移除快捷方式和登录启动项？\n此操作会关闭其托盘和聊天窗口，保留数据、会话和配置。",
                    Text,MessageBoxButtons.YesNo,MessageBoxIcon.Question,MessageBoxDefaultButton.Button2) != DialogResult.Yes) return;
                await Task.Run(delegate {
                    if (!item.archived && !Agent.CloseUI(Agent.ChannelFor(item.home)))
                        throw new InvalidOperationException("请先关闭该智能体的托盘。");
                    InstanceLauncher.Command(item.archived ? "restore" : "archive",item.name);
                });
                if (item.archived) Shortcuts.SetLinks(item,false);
                else Shortcuts.Remove(item);
            } catch (Exception e) { ShowError(e); }
            finally { Busy(false); if (!closing) Reload(item.name,false); }
        }
        protected override void Dispose(bool disposing) {
            if (disposing) { poll.Dispose(); quit.Dispose(); focus.Dispose(); }
            base.Dispose(disposing);
        }
    }
}

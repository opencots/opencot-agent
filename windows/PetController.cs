// SPDX-License-Identifier: MIT
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace OpenCoT {
    internal sealed class PetController : IDisposable {
        internal Action RequestLogin {get;set;}
        internal Action<string> ContinueChat {get;set;}
        readonly Action console,manager;
        readonly PetBridge bridge=new PetBridge();
        readonly Timer poll=new Timer { Interval=8000 };
        readonly System.Threading.SemaphoreSlim serial=new System.Threading.SemaphoreSlim(1,1);
        readonly HashSet<string> seen=new HashSet<string>();
        PetWindow pet;
        PetChat chat;
        PetData state;
        bool closed,polling,started,thinking,toggling,initial=true;
        internal PetConfig Profile { get; private set; }
        internal bool Visible { get { return pet!=null&&pet.Visible; } }
        internal PetController(Action openConsole, Action openManager) {
            console=openConsole;
            manager=openManager;
            poll.Tick+=(s,e)=>Refresh();
        }
        internal async void Start() {
            if(closed||started)return;
            started=true;
            try {
                await Load();
                if(!closed&&Profile.enabled)Display(true);
                else if(!closed&&chat==null)bridge.Park();
            } catch { /* A missing or damaged pet preference should never block the tray. */ }
        }
        internal async void Toggle() {
            if(closed||toggling)return;
            toggling=true;
            try {
                await Load();
                bool enable=!Visible;
                await Save(new {enabled=enable});
                if(!closed)Display(enable);
            } catch(Exception e){Error(e);}
            finally {toggling=false;}
        }
        async Task Load() {
            await serial.WaitAsync();
            try {
                if(Profile==null&&!closed)Profile=await bridge.Config();
            } finally { serial.Release(); }
        }
        internal async Task Save(object patch) {
            await serial.WaitAsync();
            try {
                if(closed)return;
                Profile=await bridge.Config(patch);
                if(closed)return;
                if(pet!=null)pet.Configure(Profile);
                if(chat!=null)chat.UpdatePet();
            } finally { serial.Release(); }
        }
        internal async void Preference(object patch) {
            try {await Save(patch);}catch(Exception e){Error(e);}
        }
        void Error(Exception e) {
            if(!closed)Agent.Show("桌宠设置未完成。"+e.Message);
        }
        void Display(bool enable) {
            if(enable){
                if(pet==null)pet=new PetWindow(this,console,manager);
                pet.Configure(Profile);
                if(!pet.Visible)pet.Appear();
                pet.Thinking=thinking;
                if(state!=null)pet.Status(state);
            }else if(pet!=null){
                pet.Dispose();
                pet=null;
            }
            Watch();
        }
        internal async void Chat() {
            if(closed)return;
            try {
                await Load();
                if(closed)return;
                if(chat==null)chat=new PetChat(this,bridge,console,manager);
                if(!chat.Visible) {
                    chat.Appear(Visible?(Rectangle?)pet.Bounds:null);
                    if(state!=null)chat.Status(state);
                } else chat.FocusInput();
                Watch();
            } catch(Exception e){Error(e);}
        }
        internal void Click() {
            if(chat!=null&&chat.Visible) {chat.Hide();Watch();}
            else Chat();
        }
        internal void Thinking(bool value) {
            if(closed)return;
            thinking=value;
            if(pet!=null)pet.Thinking=value;
            if(!value&&pet!=null&&Profile.notifications&&(chat==null||!chat.Visible))pet.Bubble("回复已更新，点击查看");
        }
        internal void Watch() {
            if(closed)return;
            bool needed=Visible||(chat!=null&&chat.Visible);
            poll.Interval=chat!=null&&chat.Visible?2000:8000;
            poll.Enabled=needed;
            if(needed)Refresh();
            else if(!thinking)bridge.Park();
        }
        async void Refresh() {
            if(closed||polling)return;
            polling=true;
            try {
                PetData result;
                var selected=Profile.session;
                try { result=await bridge.Call("state",new {session=selected,draftId=chat==null?null:chat.DraftId}); }
                catch { result=new PetData { state="offline" }; }
                if(closed)return;
                if(selected!=Profile.session)return;
                state=result;
                if(chat!=null)chat.Status(state);
                if(pet!=null)pet.Status(state);
                if(state.notifications==null)return;
                // First connection supplies a baseline, not an inbox replay.
                PetItem alert=null;
                var ids=new HashSet<string>();
                foreach(var item in state.notifications) {
                    if(String.IsNullOrEmpty(item.id))continue;
                    ids.Add(item.id);
                    if(!seen.Contains(item.id)&&(alert==null||item.kind=="approval"))alert=item;
                }
                seen.IntersectWith(ids); seen.UnionWith(ids);
                if(!initial&&alert!=null&&pet!=null&&Profile.notifications)
                    pet.Bubble(alert.kind=="approval"?"有操作等待你核对":alert.kind=="task"?"任务已完成":"有新消息 · 双击查看");
                initial=false;
            } finally {
                polling=false;
                if(!closed&&!poll.Enabled&&!thinking)bridge.Park();
            }
        }
        public void Dispose() {
            if(closed)return;
            closed=true;
            poll.Dispose();
            if(pet!=null)pet.Dispose();
            if(chat!=null)chat.Dispose();
            bridge.Dispose();
        }
    }

    internal sealed class PetWindow : Form {
        readonly PetController controller;
        readonly Action console,manager;
        readonly Timer animate=new Timer {Interval=80};
        readonly Timer click=new Timer {Interval=SystemInformation.DoubleClickTime+15};
        readonly ContextMenuStrip options=new ContextMenuStrip();
        readonly System.Diagnostics.Stopwatch clock=System.Diagnostics.Stopwatch.StartNew();
        PetConfig profile;
        Point anchor,origin;
        bool held,dragging,hover,online,approval,running;
        string bubble;
        double until;
        internal bool Thinking;
        float scale;
        [StructLayout(LayoutKind.Sequential,Pack=1)]
        struct Blend { internal byte op,flags,alpha,format; }
        [DllImport("user32.dll")] static extern bool UpdateLayeredWindow(IntPtr handle,IntPtr dest,ref Point at,ref Size size,IntPtr src,ref Point zero,int key,ref Blend blend,int flags);
        [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleDC(IntPtr source);
        [DllImport("gdi32.dll")] static extern IntPtr SelectObject(IntPtr dc,IntPtr h);
        [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr h);
        [DllImport("gdi32.dll")] static extern bool DeleteDC(IntPtr dc);
        protected override bool ShowWithoutActivation {get{return true;}}
        protected override CreateParams CreateParams {
            get {
                var cp=base.CreateParams;
                cp.ExStyle|=0x80000|0x80|0x8000000; // layered, tool window, no focus theft
                return cp;
            }
        }
        internal PetWindow(PetController owner,Action open,Action manage) {
            controller=owner;console=open;manager=manage;
            Text=Agent.Title+" · 桌宠";
            AutoScaleMode=AutoScaleMode.None;
            StartPosition=FormStartPosition.Manual;
            FormBorderStyle=FormBorderStyle.None;
            ShowInTaskbar=false;
            Cursor=Cursors.Hand;
            SetStyle(ControlStyles.StandardClick|ControlStyles.StandardDoubleClick,true);
            using(var gfx=Graphics.FromHwnd(IntPtr.Zero))scale=gfx.DpiX/96f;
            ClientSize=Scaled();
            click.Tick+=(s,e)=>{click.Stop();controller.Click();};
            animate.Tick+=(s,e)=>Draw();
            MouseEnter+=(s,e)=>hover=true;
            MouseLeave+=(s,e)=>hover=false;
            MouseDown+=Down;
            MouseMove+=MovePet;
            MouseUp+=Up;
            MouseCaptureChanged+=(s,e)=>{if(!Capture&&held&&Control.MouseButtons!=MouseButtons.None)held=dragging=false;};
        }
        Size Scaled(){return new Size((int)Math.Ceiling(PetArt.Width*scale),(int)Math.Ceiling(PetArt.Height*scale));}
        internal void Configure(PetConfig value) {
            profile=value;
            TopMost=value.topmost;
            if(!value.notifications)until=0;
        }
        internal void Appear() {
            var work=Screen.PrimaryScreen.WorkingArea;
            // Spread first launches along the taskbar, then remember the drag.
            int slot=(Agent.Home.ToUpperInvariant().GetHashCode()&Int32.MaxValue)%Math.Max(1,Math.Min(5,work.Width/Width-1));
            var point=new Point(work.Right-Width*(slot+1)-12,work.Bottom-Height-16);
            if(profile.x.HasValue&&profile.y.HasValue)point=new Point(profile.x.Value,profile.y.Value);
            Location=Clamp(point,Size);
            Show();Draw();animate.Start();
        }
        internal static Point Clamp(Point point,Size size) {
            var work=Screen.FromPoint(new Point(point.X+size.Width/2,point.Y+size.Height/2)).WorkingArea;
            return new Point(Math.Max(work.Left,Math.Min(work.Right-size.Width,point.X)),Math.Max(work.Top,Math.Min(work.Bottom-size.Height,point.Y)));
        }
        protected override void WndProc(ref Message m) {
            base.WndProc(ref m);
            if(m.Msg==0x2e0) { // WM_DPICHANGED
                scale=Math.Max(.75f,Math.Min(4f,(m.WParam.ToInt64()&65535)/96f));
                ClientSize=Scaled();
            }
            if(m.Msg==0x7e||m.Msg==0x2e0)Location=Clamp(Location,Size);
        }
        internal void Status(PetData state){
            online=state.state=="ready";
            approval=state.ownerPending>0||state.workState=="waiting"||state.approvals!=null&&state.approvals.Length>0;
            running=state.busy||state.workState=="running";
        }
        internal void Bubble(string text){bubble=text;until=clock.Elapsed.TotalSeconds+5;}
        void Draw() {
            if(!Visible||IsDisposed||profile==null)return;
            double t=clock.Elapsed.TotalSeconds;
            string line=t<until?bubble:hover?(online?"单击聊天 · 右键设置":"当前离线 · 双击配置"):null;
            string state=!online?"offline":approval&&profile.notifications?"approval":Thinking||running?"thinking":t<until?"done":"ready";
            animate.Interval=held||Thinking||hover||t<until?65:135;
            using(var bitmap=PetArt.Frame(scale,profile.character,Agent.InstanceName,state,t,dragging,hover,line)) {
                var dc=CreateCompatibleDC(IntPtr.Zero);
                IntPtr handle=IntPtr.Zero,old=IntPtr.Zero;
                try {
                    handle=bitmap.GetHbitmap(Color.FromArgb(0));
                    old=SelectObject(dc,handle);
                    var pt=Location;var size=bitmap.Size;var zero=Point.Empty;
                    var blend=new Blend {alpha=255,format=1};
                    UpdateLayeredWindow(Handle,IntPtr.Zero,ref pt,ref size,dc,ref zero,0,ref blend,2);
                } finally {
                    if(old!=IntPtr.Zero)SelectObject(dc,old);
                    if(handle!=IntPtr.Zero)DeleteObject(handle);
                    if(dc!=IntPtr.Zero)DeleteDC(dc);
                }
            }
        }
        void Down(object sender, MouseEventArgs e) {
            if(e.Button!=MouseButtons.Left)return;
            if(e.Clicks>=2){click.Stop();held=false;console();return;}
            held=true;dragging=false;
            anchor=Cursor.Position;origin=Location;Capture=true;
        }
        void MovePet(object sender,MouseEventArgs e) {
            if(!held)return;
            int dx=Cursor.Position.X-anchor.X,dy=Cursor.Position.Y-anchor.Y;
            if(Math.Abs(dx)+Math.Abs(dy)>5)dragging=true;
            if(!dragging)return;
            click.Stop();Location=Clamp(new Point(origin.X+dx,origin.Y+dy),Size);
        }
        void Up(object sender,MouseEventArgs e) {
            if(e.Button==MouseButtons.Right){click.Stop();MenuAt(Cursor.Position);return;}
            if(!held||e.Button!=MouseButtons.Left)return;
            held=false;Capture=false;
            if(dragging){dragging=false;controller.Preference(new {x=Left,y=Top});}
            else click.Start();
        }
        void MenuAt(Point where) {
            while(options.Items.Count>0)options.Items[0].Dispose();
            var title=options.Items.Add(Agent.InstanceName);
            title.Enabled=false;
            options.Items.Add("快捷聊天",null,(s,e)=>controller.Chat());
            options.Items.Add("管理控制台",null,(s,e)=>console());
            options.Items.Add("切换或管理实例",null,(s,e)=>manager());
            options.Items.Add(new ToolStripSeparator());
            var choose=new ToolStripMenuItem("更换角色");
            for(int i=0;i<PetArt.Ids.Length;i++){
                var character=PetArt.Ids[i];
                var item=new ToolStripMenuItem(PetArt.Names[i],null,(s,e)=>controller.Preference(new {character}));
                item.Checked=profile.character==character;
                choose.DropDownItems.Add(item);
            }
            options.Items.Add(choose);
            options.Items.Add(new ToolStripMenuItem("保持置顶",null,(s,e)=>controller.Preference(new {topmost=!profile.topmost})){Checked=profile.topmost});
            options.Items.Add(new ToolStripMenuItem("消息与审批气泡",null,(s,e)=>controller.Preference(new {notifications=!profile.notifications})){Checked=profile.notifications});
            options.Items.Add(new ToolStripSeparator());
            options.Items.Add("隐藏桌宠",null,(s,e)=>controller.Toggle());
            options.Show(where);
        }
        protected override void Dispose(bool disposing) {
            if(disposing){animate.Dispose();click.Dispose();options.Dispose();}
            base.Dispose(disposing);
        }
    }
}

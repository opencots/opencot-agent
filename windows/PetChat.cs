// SPDX-License-Identifier: MIT
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Linq;
using System.Text;
using System.Web.Script.Serialization;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace OpenCoT {
    internal sealed class PetChat : Form {
        static readonly Color ink=PetStyle.Ink,muted=PetStyle.Muted,mint=PetStyle.Mint,soft=PetStyle.Soft,surface=PetStyle.Surface;
        readonly PetController owner;
        readonly PetBridge bridge;
        readonly Action console;
        readonly Panel head=new Panel(), composer=new Panel(),body=new Panel();
        readonly PictureBox face=new PictureBox {SizeMode=PictureBoxSizeMode.Zoom};
        readonly Label caption=new Label(),subtitle=new Label(),hint=new Label();
        readonly PetChoice sessions=new PetChoice("会话"),models=new PetChoice("会话模型");
        readonly PetConversation history=new PetConversation(Agent.InstanceName);
        readonly Label placeholder=new Label{Text="输入消息，或问问我能做什么…",BackColor=Color.White,ForeColor=Color.FromArgb(114,133,141)};
        sealed class MessageBoxInput : TextBox {
            internal bool Composing;
            protected override void WndProc(ref Message m) {
                if(m.Msg==0x010D)Composing=true; // WM_IME_STARTCOMPOSITION
                if(m.Msg==0x010E)Composing=false;
                base.WndProc(ref m);
            }
        }
        readonly CheckBox execute=new CheckBox { Text="本次执行任务",AccessibleName="本次执行任务，敏感操作需到网页审批", Visible=false };
        readonly MessageBoxInput draft=new MessageBoxInput {Name="draft",BorderStyle=BorderStyle.None,Multiline=true,
            ScrollBars=ScrollBars.None,AcceptsReturn=true,MaxLength=12000,AccessibleName="消息内容",ForeColor=ink};
        readonly Button submit=Btn("发送",true), add=Btn("新会话"),open=Btn("到网页继续"),
            manager=Btn("实例"),review=Btn("查看待审批事项");
        readonly Timer progress=new Timer {Interval=390};
        readonly Font regular=new Font("Microsoft YaHei UI",9.75f);
        readonly Font small=new Font("Microsoft YaHei UI",8.75f);
        readonly Font bold=new Font("Microsoft YaHei UI",9.75f,FontStyle.Bold);
        readonly Font title=new Font("Microsoft YaHei UI",11.25f,FontStyle.Bold);
        readonly Dictionary<string,string> drafts=new Dictionary<string,string>();
        string current,requestId,replySoFar,character;
        bool busy,checking,cancelling,disposed,executing,peerBusy;
        string revision,workState;
        bool HasReview {get{return waiting.Length>0||workState=="waiting"||workState=="running";}}
        float scale;
        PetItem[] waiting=new PetItem[0];

        sealed class Option {
            internal string key,text;
            public override string ToString(){return text;}
        }
        static Button Btn(string text,bool primary=false) {
            var b=new PetButton {Text=text,AccessibleName=text,FlatStyle=FlatStyle.Flat,Cursor=Cursors.Hand,
                ForeColor=primary?Color.White:mint,BackColor=primary?mint:soft,UseVisualStyleBackColor=false};
            b.FlatAppearance.BorderSize=0;
            return b;
        }
        internal PetChat(PetController controller, PetBridge client, Action openConsole,Action manage) {
            owner=controller;bridge=client;console=openConsole;
            Text=Agent.Title+" · 快捷聊天";
            StartPosition=FormStartPosition.Manual;
            AutoScaleMode=AutoScaleMode.None;
            ShowIcon=false;
            Font=regular;
            BackColor=surface;
            DoubleBuffered=true;
            KeyPreview=true;
            using(var gfx=Graphics.FromHwnd(IntPtr.Zero))scale=gfx.DpiX/96f;
            head.BackColor=Color.White;
            caption.Font=title;caption.ForeColor=ink;
            subtitle.ForeColor=muted;subtitle.Font=small;
            foreach(var s in new[]{caption,subtitle,hint}){
                s.TextAlign=ContentAlignment.MiddleLeft;s.UseMnemonic=false;s.AutoEllipsis=true;
            }
            hint.ForeColor=muted;hint.Font=small;
            hint.Text="Enter 发送 · Shift + Enter 换行";
            head.Controls.AddRange(new Control[]{face,caption,subtitle,manager,open,sessions,add});
            body.BackColor=surface;
            body.Controls.Add(history);
            composer.BackColor=Color.White;
            composer.Controls.AddRange(new Control[]{placeholder,draft,hint,models,submit,execute});
            placeholder.Click+=(s,e)=>draft.Focus();
            draft.TextChanged+=(s,e)=>{placeholder.Visible=draft.TextLength==0;Arrange();};
            placeholder.Cursor=Cursors.IBeam;
            submit.Font=bold;submit.Name="submit";
            review.BackColor=Color.FromArgb(255,241,210);
            review.ForeColor=Color.FromArgb(124,74,12);
            review.Visible=false;review.UseMnemonic=false;
            Controls.AddRange(new Control[]{head,body,review,composer});
            MinimumSize=SizeFromClientSize(new Size(Px(355),Px(420)));
            ClientSize=new Size(Px(438),Px(590));
            Resize+=(s,e)=>Arrange();
            FormClosing+=(s,e)=>{
                if(e.CloseReason==CloseReason.UserClosing){e.Cancel=true;Hide();owner.Watch();}
            };
            KeyDown+=(s,e)=>{
                if(e.KeyCode==Keys.Escape){
                    e.SuppressKeyPress=true;Hide();owner.Watch();
                }
            };
            submit.Click+=(s,e)=>SendOrCancel();
            draft.KeyDown+=(s,e)=>{
                if(draft.Composing)return;
                if(e.KeyCode==Keys.Enter&&!e.Shift){
                    e.SuppressKeyPress=true;
                    if(!busy&&requestId==null)SendOrCancel();
                }
            };
            manager.Click+=(s,e)=>manage();
            open.Click+=(s,e)=>Continue(false);
            review.Click+=(s,e)=>Inspect();
            add.Click+=(s,e)=>SelectSession("pet-"+Guid.NewGuid().ToString("N"));
            execute.Font=small;execute.ForeColor=muted;
            progress.Tick+=(s,e)=>CheckProgress();
            current=owner.Profile.session??"main";
            Arrange();
            UpdatePet();
        }
        int Px(int n) {return (int)Math.Round(n*scale);}
        void Arrange() {
            int w=ClientSize.Width,h=ClientSize.Height;
            int gap=Px(10),left=Px(15),right=w-left;
            head.SetBounds(0,0,w,Px(97));
            face.SetBounds(left,Px(4),Px(45),Px(46));
            manager.SetBounds(right-Px(154),Px(14),Px(50),Px(29));
            open.SetBounds(right-Px(97),Px(14),Px(97),Px(29));
            caption.SetBounds(Px(67),Px(5),Math.Max(0,manager.Left-Px(71)),Px(24));
            subtitle.SetBounds(Px(67),Px(29),Math.Max(0,manager.Left-Px(69)),Px(21));
            add.SetBounds(right-Px(76),Px(57),Px(76),Px(30));
            sessions.SetBounds(left,Px(56),Math.Max(0,add.Left-left-gap),Px(32));
            review.SetBounds(gap,head.Bottom+gap,w-2*gap,Px(33));
            int height=Px(draft.Lines.Length>2?166:123);
            composer.SetBounds(gap,h-height-gap,w-2*gap,height);
            draft.SetBounds(Px(13),Px(10),composer.Width-Px(24),height-Px(82));
            placeholder.Bounds=new Rectangle(draft.Left+Px(5),draft.Top+Px(1),draft.Width-Px(7),Px(26));
            hint.SetBounds(Px(13),draft.Bottom+Px(3),composer.Width-Px(135),Px(22));
            execute.SetBounds(composer.Width-Px(117),hint.Top,Px(111),Px(22));
            submit.SetBounds(composer.Width-Px(92),height-Px(42),Px(80),Px(32));
            models.SetBounds(Px(12),submit.Top,submit.Left-Px(22),Px(32));
            int top=(HasReview?review.Bottom:head.Bottom)+gap;
            body.SetBounds(0,top-gap,w,Math.Max(0,composer.Top-top+gap));
            history.SetBounds(0,HasReview?gap:0,body.Width,Math.Max(0,body.Height-(HasReview?gap:0)));
        }
        void Continue(bool reviewTask) {
            if(owner.ContinueChat==null){console();return;}
            // The private stdin pipe carries the payload. No draft, session ID
            // or capability is appended to a command line or to the page URL.
            var json=new JavaScriptSerializer().Serialize(new {session=current,draft=draft.Text,review=reviewTask});
            owner.ContinueChat(Convert.ToBase64String(Encoding.UTF8.GetBytes(json)));
        }
        internal void Appear(Rectangle? near) {
            var area=(near.HasValue?Screen.FromRectangle(near.Value):Screen.FromPoint(Cursor.Position)).WorkingArea;
            var r=near??new Rectangle(area.Right,area.Bottom,0,0);
            if(Width>area.Width||Height>area.Height)Size=new Size(Math.Min(Width,area.Width),Math.Min(Height,area.Height));
            int x=r.Left-Width-Px(8);
            if(x<area.Left&&r.Right+Width<=area.Right)x=r.Right+Px(8);
            Location=new Point(Math.Max(area.Left,Math.Min(area.Right-Width,x)),Math.Max(area.Top,Math.Min(area.Bottom-Height,r.Bottom-Height-Px(8))));
            Show();Activate();FocusInput();
            if(requestId==null&&!busy)Reload();
        }
        internal void FocusInput() {
            if(WindowState==FormWindowState.Minimized)WindowState=FormWindowState.Normal;
            Activate();
            draft.Focus();
        }
        internal void UpdatePet() {
            var cfg=owner.Profile;
            if(character==cfg.character&&face.Image!=null)return;
            character=cfg.character;
            var old=face.Image;
            face.Image=PetArt.Portrait(character,Px(128));
            history.Portrait(face.Image);
            if(old!=null)old.Dispose();
            caption.Text=Agent.InstanceName;
            var theme=(cfg.themes??new PetItem[0]).FirstOrDefault(t=>t.id==character);
            if(theme!=null&&theme.accent!=null&&System.Text.RegularExpressions.Regex.IsMatch(theme.accent,@"\A#[0-9a-fA-F]{6}\z")) {
                var c=ColorTranslator.FromHtml(theme.accent);
                head.BackColor=Color.FromArgb(250+c.R/50,250+c.G/50,250+c.B/50);
            }
        }
        internal void Status(PetData d) {
            if(disposed)return;
            waiting=d.approvals??new PetItem[0];
            bool online=d.state=="ready";
            workState=d.workState;
            execute.Visible=online&&d.canRun;
            if(!online||!d.canRun)execute.Checked=false;
            review.Visible=HasReview;
            if(workState=="waiting")review.Text="当前任务等待审批 · 去网页核对  ›";
            else if(workState=="running")review.Text="当前任务执行中 · 查看任务详情  ›";
            else if(waiting.Length>0)review.Text="有 "+waiting.Length+" 项审批待核对   ›";
            if(Visible&&online&&!busy){
                if(peerBusy!=d.busy){
                    peerBusy=d.busy;
                    Lock(false);
                    Note(peerBusy?"另一窗口正在处理此会话…":"Enter 发送 · Shift + Enter 换行");
                }
                if(!peerBusy&&revision!=null&&revision!=d.boot+":"+d.rev)Reload();
            }
            subtitle.ForeColor=online?mint:muted;
            subtitle.Text=(online?"在线":"离线 · 请在控制台启动")+"   ·   "+PetArt.Names[PetArt.Index(character)];
            Arrange();
        }
        void Inspect() {
            if(workState=="waiting"||workState=="running"){Continue(true);return;}
            if(waiting.Length==0)return;
            // An alert never grants a capability. Use the existing review
            // flow in the console for the complete operation and confirmation.
            string detail=String.Join("\r\n\r\n",waiting.Take(5).Select(item=>
                (item.title??"请核对操作")+"\r\n"+(item.detail??"")));
            if(waiting.Length>5)detail+="\r\n另有 "+(waiting.Length-5)+" 项。";
            if(MessageBox.Show(this,detail+"\r\n\r\n请在控制台核对完整参数。现在打开吗？",Agent.Title+" · 待审批",
                MessageBoxButtons.YesNo,MessageBoxIcon.Information,MessageBoxDefaultButton.Button2)==DialogResult.Yes)console();
        }
        void Lock(bool value) {
            if(disposed)return;
            busy=value;
            sessions.Enabled=add.Enabled=!value;
            open.Enabled=!value||requestId!=null;
            models.Enabled=execute.Enabled=!value&&!peerBusy;
            submit.Enabled=(!value&&!peerBusy)||(requestId!=null&&!cancelling&&!executing);
            submit.Text=executing?"执行中":requestId!=null?(cancelling?"停止中":"停止"):"发送";
            submit.AccessibleName=submit.Text;
            submit.BackColor=requestId==null?mint:Color.FromArgb(177,68,53);
        }
        void Note(string text,bool problem=false) {
            if(disposed)return;
            hint.ForeColor=problem?Color.FromArgb(171,69,45):muted;
            hint.Text=text;
        }
        void Fault(Exception e){Note(e.Message,true);}
        void Render(PetData d) {
            history.ClearMessages();
            foreach(var m in d.messages??new PetItem[0]){
                history.Add(m.text,m.role=="user");
            }
        }
        void Fill(PetChoice box,IEnumerable<Option> items,string selected,string fallback) {
            box.Clear();
            box.Text=fallback;
            foreach(var item in items) {
                string key=item.key;
                var text=item.text;
                bool match=key==selected;
                if(match)box.Text=text;
                box.Add(text,match,()=>{
                    if(box==sessions){if(key!=current)SelectSession(key);}
                    else SelectModel(key);
                });
            }
            box.Invalidate();
        }
        async Task Catalog() {
            var d=await bridge.Call("models",new {session=current});
            if(disposed)return;
            var choices=new List<Option> { new Option {key="",text="跟随实例主模型"} };
            choices.AddRange((d.items??new PetItem[0]).Select(m=>new Option{key=m.name,text=m.name+" · "+m.model}));
            Fill(models,choices,d.current??"","在控制台配置模型");
        }
        async Task Sessions() {
            var d=await bridge.Call("sessions");
            if(disposed)return;
            Fill(sessions,(d.items??new PetItem[0]).Select(m=>new Option{key=m.id,text=String.IsNullOrWhiteSpace(m.title)?m.id:m.title}),
                current,current=="pet"?"桌宠会话":"新会话 · "+current.Substring(0,Math.Min(10,current.Length)));
        }
        async Task LoadConversation() {
            Note("正在读取会话…");
            var d=await bridge.Call("history",new {session=current});
            if(disposed)return;
            Render(d);
            revision=d.boot+":"+d.rev;
            peerBusy=d.busy;
            if(Visible&&ContainsFocus&&d.rev>0)await bridge.Call("seen",new {session=current,patch=new {rev=d.rev}});
            await Sessions();
            await Catalog();
            Note(peerBusy?"另一窗口正在处理此会话…":"Enter 发送 · Shift + Enter 换行");
        }
        async void Reload() {
            if(busy||disposed)return;
            Lock(true);
            try {await LoadConversation();}
            catch(Exception e){Fault(e);}
            finally {Lock(false);}
        }
        async void SelectSession(string id) {
            if(busy||disposed)return;
            Lock(true);
            try {
                await owner.Save(new {session=id});
                if(disposed)return;
                execute.Checked=false;
                revision=null;workState=null;peerBusy=false;
                review.Visible=false;
                if(draft.TextLength>0)drafts[current]=draft.Text;
                else drafts.Remove(current);
                current=id;
                string pending;
                draft.Text=drafts.TryGetValue(current,out pending)?pending:"";
                history.ClearMessages();
                Fill(sessions,new Option[0],current,current=="pet"?"桌宠会话":current);
                models.Clear();
                await LoadConversation();
            } catch(Exception e){
                // Never leave the selector pointing at a different recipient.
                if(!disposed)Fill(sessions,new Option[0],current,current);
                Fault(e);
            } finally {Lock(false);}
        }
        async void SelectModel(string name) {
            if(busy||disposed||name==null)return;
            Lock(true);
            try {
                var result=await bridge.Call("model",new {session=current,name});
                if(disposed)return;
                if(!String.IsNullOrWhiteSpace(result.reply)){
                    history.Add(result.reply,false);
                }
                Note(result.current==name?"已更新当前会话的模型。":"请查看模型设置回复。");
            }catch(Exception e){
                if(!disposed)models.Clear();
                Fault(e);
            }
            try {if(!disposed)await Catalog();}catch(Exception e){Fault(e);}
            finally{Lock(false);}
        }
        async void CheckProgress() {
            string id=requestId;
            if(disposed||checking||id==null||cancelling)return;
            checking=true;
            try {
                var d=await bridge.Call("progress",new {session=current,requestId=id});
                if(disposed||requestId!=id||String.IsNullOrEmpty(d.text)||d.text==replySoFar)return;
                replySoFar=d.text;
                history.ReplaceLast(replySoFar);
            } catch { /* The send result is authoritative. */ }
            finally {checking=false;}
        }
        async void SendOrCancel() {
            if(disposed||cancelling)return;
            if(requestId!=null){
                var id=requestId;
                cancelling=true;Lock(true);
                try {
                    await bridge.Call("cancel",new {session=current,requestId=id});
                    if(requestId==id)Note("已请求停止，正在核对结果…");
                }catch(Exception e){
                    if(requestId==id){cancelling=false;Lock(true);Fault(e);}
                }
                return;
            }
            var prompt=draft.Text.Trim();
            if(busy||peerBusy||prompt.Length==0)return;
            executing=execute.Checked;
            execute.Checked=false;
            requestId=Guid.NewGuid().ToString("N");replySoFar="";
            owner.Thinking(true);
            Lock(true);
            draft.Clear();
            drafts.Remove(current);
            history.Add(prompt,true);
            history.Add("",false);

            Note(executing?"正在执行，审批请到网页核对":"正在生成…");
            if(!executing)progress.Start();
            try {
                var result=await bridge.Call("send",new {session=current,prompt,requestId,execute=executing});
                if(disposed)return;
                history.ReplaceLast(result.reply);
                Note("Enter 发送 · Shift + Enter 换行");
            }catch(Exception e){
                if(disposed)return;
                history.ReplaceLast((String.IsNullOrEmpty(replySoFar)?"":replySoFar+"\n")+
                    (cancelling?"[已请求停止]":"[未获取完整回复]"));
                if(!cancelling&&draft.TextLength==0)draft.Text=prompt;
                Fault(e);
            }finally{
                if(!disposed){
                    progress.Stop();requestId=null;cancelling=false;executing=false;
                    Lock(true);owner.Thinking(false);
                }
            }
            if(disposed)return;
            try {await Sessions();await Catalog();}catch{}
            finally {Lock(false);}
        }
        protected override void Dispose(bool disposing) {
            if(disposing&&!disposed){
                disposed=true;
                progress.Dispose();
                if(face.Image!=null)face.Image.Dispose();
                regular.Dispose();small.Dispose();bold.Dispose();title.Dispose();
            }
            base.Dispose(disposing);
        }
    }
}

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
    internal sealed partial class PetChat : Form {
        static readonly Color ink=PetStyle.Ink,muted=PetStyle.Muted,mint=PetStyle.Mint,soft=PetStyle.Soft,surface=PetStyle.Surface;
        readonly PetController owner;
        readonly PetBridge bridge;
        readonly Action console;
        readonly Panel head=new Panel(), composer=new Panel(),body=new Panel();
        readonly PictureBox face=new PictureBox {SizeMode=PictureBoxSizeMode.Zoom};
        readonly LinkLabel relogin=new LinkLabel{Text="重新登录  ›",AccessibleName="重新登录 OpenCoT ID",Visible=false,TabStop=true,TextAlign=ContentAlignment.MiddleLeft};
        bool loginNeeded;
        DateTime lastLogin;
        readonly Label caption=new Label(),subtitle=new Label(),hint=new Label();
        readonly PetChoice sessions=new PetChoice("会话"),models=new PetChoice("会话模型");
        readonly PetConversation history=new PetConversation(Agent.InstanceName);
        readonly Label placeholder=new Label{Text="输入消息，或拖入、粘贴文件…",BackColor=Color.White,ForeColor=Color.FromArgb(114,133,141)};
        sealed class MessageBoxInput : TextBox {
            internal bool Composing;
            internal Func<bool> PasteFiles;
            protected override void WndProc(ref Message m) {
                if(m.Msg==0x0302&&!Composing&&PasteFiles!=null&&PasteFiles())return; // WM_PASTE
                if(m.Msg==0x010D)Composing=true; // WM_IME_STARTCOMPOSITION
                if(m.Msg==0x010E)Composing=false;
                base.WndProc(ref m);
            }
        }
        readonly CheckBox execute=new CheckBox { Text="本次执行任务",AccessibleName="本次执行任务，需要确认时可在小窗核对", Visible=false };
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
        string revision,workState,taskId,approvalId,quoteId,copyText,copyId,receipt;
        int readRev,ack;
        readonly Button context=Btn("引用原文  ×");
        readonly Dictionary<string,string> quotes=new Dictionary<string,string>();
        readonly Dictionary<string,string> checks=new Dictionary<string,string>();
        internal string DraftId {get{return copyId;}}
        void ContextBar(){
            context.Visible=quoteId!=null;
            inspectFiles.Visible=removeFile.Visible=HasFiles;
            inspectFiles.Text=HasFiles?(files.Count==1?"":files.Count+" 个附件 · ")+files.Last().Name:"";
            inspectFiles.AccessibleName="预览附件 "+inspectFiles.Text;
            if(HasFiles||quoteId!=null)execute.Checked=false;
            execute.Enabled=!HasFiles&&quoteId==null&&!busy&&!peerBusy;
            Arrange();
        }
        void Cite(string id,string text){
            if(busy)return;
            quoteId=id;ContextBar();
            Note("引用 · "+text.Replace("\n"," ").Substring(0,Math.Min(text.Length,32)));
            draft.Focus();
        }
        async void MarkSeen(){
            if(disposed||!Visible||!ContainsFocus||WindowState==FormWindowState.Minimized||!history.AtEnd||readRev<=ack)return;
            int rev=readRev;
            string name=current;
            ack=rev;
            try{await bridge.Call("seen",new {session=name,patch=new {rev}});}
            catch{if(name==current&&ack==rev)ack=0;}
        }
        int ownerPending;
        Form reviews;
        bool HasReview {get{return ownerPending>0||waiting.Length>0||workState=="waiting"||workState=="running";}}
        float scale;
        PetItem[] waiting=new PetItem[0];

        sealed class Option {
            internal string key,text,detail;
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
            relogin.Font=small;relogin.LinkColor=relogin.VisitedLinkColor=mint;
            relogin.LinkClicked+=delegate{
                if(!loginNeeded||DateTime.UtcNow-lastLogin<TimeSpan.FromSeconds(2))return;
                lastLogin=DateTime.UtcNow;
                if(owner.RequestLogin!=null)owner.RequestLogin();else console();
            };
            foreach(var s in new[]{caption,subtitle,hint}){
                s.TextAlign=ContentAlignment.MiddleLeft;s.UseMnemonic=false;s.AutoEllipsis=true;
            }
            hint.ForeColor=muted;hint.Font=small;
            hint.Text="Enter 发送 · Shift + Enter 换行";
            head.Controls.AddRange(new Control[]{face,caption,subtitle,relogin,manager,open,sessions,add});
            body.BackColor=surface;
            body.Controls.Add(history);
            body.Controls.Add(setupPane);
            setupPane.BringToFront();
            history.ReachedEnd+=MarkSeen;
            history.Quote=Cite;
            history.Open=(id,task)=>Transfer(id,task,null);
            history.Answer=(id,value)=>{
                if(busy||draft.TextLength!=0){Note("请先处理当前草稿。");return;}
                Cite(id,value);draft.Text="补充回答："+value;draft.SelectionStart=draft.TextLength;
            };
            Activated+=(s,e)=>MarkSeen();
            AttachHandlers();
            history.EnableReader(bridge,()=>current,paths=>{
                if(!CanAttach||paths.Length==0)return;
                var data=new DataObject();
                data.SetData(DataFormats.FileDrop,paths);
                AcceptData(data);
            });
            context.Visible=false;
            context.Click+=(s,e)=>{quoteId=null;ContextBar();Note("已移除引用。");};
            composer.BackColor=Color.White;
            composer.Controls.AddRange(new Control[]{placeholder,draft,hint,models,submit,execute,attach,paste,suggest,context,inspectFiles,removeFile});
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
                if(!setupPane.ContainsFocus&&!draft.Focused&&e.Control&&e.KeyCode==Keys.V&&!e.Alt&&PasteFiles()){
                    e.SuppressKeyPress=true;return;
                }
                if(e.KeyCode==Keys.Escape){
                    e.SuppressKeyPress=true;Hide();owner.Watch();
                }
            };
            submit.Click+=(s,e)=>SendOrCancel();
            draft.KeyDown+=(s,e)=>{
                if(draft.Composing)return;
                if(((e.Control&&e.KeyCode==Keys.V&&!e.Alt)||(e.Shift&&e.KeyCode==Keys.Insert))&&PasteFiles()){
                    e.SuppressKeyPress=true;return;
                }
                if(e.KeyCode==Keys.Enter&&!e.Shift){
                    e.SuppressKeyPress=true;
                    if(!busy&&requestId==null)SendOrCancel();
                }
            };
            execute.CheckedChanged+=(s,e)=>attach.Enabled=CanAttach;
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
            relogin.Bounds=subtitle.Bounds;
            add.SetBounds(right-Px(76),Px(57),Px(76),Px(30));
            sessions.SetBounds(left,Px(56),Math.Max(0,add.Left-left-gap),Px(32));
            review.SetBounds(gap,head.Bottom+gap,w-2*gap,Px(33));
            int extra=Px((quoteId!=null?31:0)+(HasFiles?31:0));
            int height=Px(draft.Lines.Length>2?166:123)+extra;
            context.SetBounds(Px(10),Px(3),w-2*gap-Px(20),Px(28));
            composer.SetBounds(gap,h-height-gap,w-2*gap,height);
            int fileTop=Px(quoteId!=null?34:3);
            removeFile.SetBounds(composer.Width-Px(42),fileTop,Px(32),Px(28));
            bool needs=NeedsModel();
            suggest.Visible=needs;
            if(needs){
                var suggested=Compatible();
                suggest.Text=suggested==null?"不支持":suggested.model=="gpt-6.3-astra"?"切到 Astra":"切换模型";
                suggest.AccessibleName=suggested==null?"模型不支持此附件":"切换至 "+suggested.model;
                suggest.SetBounds(removeFile.Left-Px(90),fileTop,Px(86),Px(28));
            }
            inspectFiles.SetBounds(Px(10),fileTop,(needs?suggest.Left:removeFile.Left)-Px(14),Px(28));
            draft.SetBounds(Px(13),Px(10)+extra,composer.Width-Px(24),height-extra-Px(82));
            placeholder.Bounds=new Rectangle(draft.Left+Px(5),draft.Top+Px(1),draft.Width-Px(7),Px(26));
            hint.SetBounds(Px(13),draft.Bottom+Px(3),composer.Width-Px(135),Px(22));
            execute.SetBounds(composer.Width-Px(117),hint.Top,Px(111),Px(22));
            submit.SetBounds(composer.Width-Px(92),height-Px(42),Px(80),Px(32));
            attach.SetBounds(submit.Left-Px(61),submit.Top,Px(54),Px(32));
            paste.SetBounds(attach.Left-Px(53),submit.Top,Px(46),Px(32));
            models.SetBounds(Px(12),submit.Top,paste.Left-Px(20),Px(32));
            int top=(HasReview?review.Bottom:head.Bottom)+gap;
            body.SetBounds(0,top-gap,w,Math.Max(0,composer.Top-top+gap));
            history.SetBounds(0,HasReview?gap:0,body.Width,Math.Max(0,body.Height-(HasReview?gap:0)));
            FitCard();
        }
        void Continue(bool reviewTask) {
            Transfer(null,reviewTask?taskId:null,reviewTask?approvalId:null,reviewTask);
        }
        void Transfer(string anchor,string task,string request,bool reviewTask=false) {
            if(owner.ContinueChat==null){console();return;}
            // The private stdin pipe carries the payload. No draft, session ID
            // or capability is appended to a command line or to the page URL.
            if(copyText!=draft.Text||copyId==null||HasFiles||quoteId!=null)
                copyId=draft.TextLength>0?Guid.NewGuid().ToString():null;
            copyText=draft.Text;
            var json=new JavaScriptSerializer().Serialize(new {session=current,draft=copyText,review=reviewTask,draftId=copyId,anchor,taskId=task,approvalId=request});
            if(HasFiles||quoteId!=null)Note("只复制文字，附件和引用保留在小窗。");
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
            if(Visible&&!busy&&(d.hasSetup||setup!=null))PollSetup();
            ownerPending=d.ownerPending;
            waiting=d.approvals??new PetItem[0];
            bool online=d.state=="ready";
            bool restored=loginNeeded&&online&&!d.loginNeeded&&!d.accountOffline;
            loginNeeded=online&&d.loginNeeded;
            relogin.Visible=loginNeeded;
            subtitle.Visible=!loginNeeded;
            workState=d.workState;
            taskId=d.taskId;approvalId=d.approvalId;
            if(d.draftSent&&copyId!=null&&d.draftId==copyId){
                Note(draft.Text==copyText?"这份草稿已在网页发送。":"旧草稿已发送，新内容已保留。");
                if(draft.Text==copyText&&!HasFiles&&quoteId==null)draft.Clear();
                copyId=null;
            }
            MarkSeen();
            execute.Visible=online&&d.canRun;
            if(!online||!d.canRun)execute.Checked=false;
            review.Visible=HasReview;
            if(ownerPending>0)review.Text="有 "+ownerPending+" 项操作等你确认 · 在这里核对  ›";
            else if(workState=="waiting")review.Text="当前任务等待审批 · 去网页核对  ›";
            else if(workState=="running")review.Text="当前任务执行中 · 查看任务详情  ›";
            else if(waiting.Length>0)review.Text="有 "+waiting.Length+" 项审批待核对   ›";
            if(Visible&&online&&!busy){
                if(peerBusy!=d.busy){
                    peerBusy=d.busy;
                    Lock(false);
                    Note(peerBusy?"另一窗口正在处理此会话…":"Enter 发送 · Shift + Enter 换行");
                }
                if(!peerBusy&&(restored||(revision!=null&&revision!=d.boot+":"+d.rev)))Reload();
            }
            subtitle.ForeColor=online?mint:muted;
            subtitle.Text=!online?"离线 · 请在控制台启动":d.accountOffline?"账号暂时无法连接":String.IsNullOrEmpty(d.ownerName)?"在线 · "+PetArt.Names[PetArt.Index(character)]:"在线 · "+(d.ownerName=="本机主人"?d.ownerName:"主人 "+d.ownerName);
            if(online&&!d.accountOffline&&(d.folderBound||!String.IsNullOrEmpty(d.folder)))
                subtitle.Text=(d.folderBound?"本会话 · ":"默认目录 · ")+(String.IsNullOrEmpty(d.folder)?"基础目录":d.folder);
            Arrange();
        }
        // An independent non-modal window stays responsive during a chat run.
        // Capture the reviewed id in each handler. Never reuse an old choice
        // when the selection changes or a different session starts a task.
        async void ReviewOwner() {
            if(reviews!=null&&!reviews.IsDisposed){reviews.Activate();return;}
            var win=reviews=new Form{Text=Agent.Title+" · 主人确认",ShowIcon=false,Font=regular,
                StartPosition=FormStartPosition.CenterParent,BackColor=surface,ForeColor=ink,
                ClientSize=new Size(Px(486),Px(472)),MinimumSize=new Size(Px(340),Px(290)),Padding=new Padding(Px(12))};
            var list=new ComboBox {Dock=DockStyle.Top,DropDownStyle=ComboBoxStyle.DropDownList,AccessibleName="待确认操作"};
            var detail=new TextBox{ReadOnly=true,Dock=DockStyle.Fill,Multiline=true,ScrollBars=ScrollBars.Vertical,
                BackColor=Color.White,ForeColor=ink,BorderStyle=BorderStyle.FixedSingle,AccessibleName="操作详情",TabStop=true};
            var bar=new FlowLayoutPanel{Dock=DockStyle.Bottom,AutoSize=true,Padding=new Padding(0,Px(6),0,0)};
            win.Controls.AddRange(new Control[]{detail,list,bar});
            win.FormClosed+=(s,e)=>{if(reviews==win)reviews=null;};
            win.Show(this);
            try{
                var items=(await bridge.Call("reviews")).items;
                if(win.IsDisposed)return;
                if(items==null||items.Length==0){detail.Text="当前没有待确认操作。";return;}
                foreach(var item in items)list.Items.Add(item.title);
                list.SelectedIndexChanged+=async delegate {
                    int i=list.SelectedIndex;
                    if(i<0)return;
                    var item=items[i];
                    while(bar.Controls.Count>0)bar.Controls[0].Dispose();
                    detail.Text="正在核对…";
                    try{
                        var data=await bridge.Call("inspect",new {session=item.session,reviewId=item.id});
                        if(win.IsDisposed||i!=list.SelectedIndex)return;
                        detail.Text=data.text.Replace("\n","\r\n");detail.Select(0,0);
                        bool later=data.state=="deferred";
                        Action<string,string> addButton=(label,choice)=>{
                            var b=Btn(label,choice=="approve"||choice=="resume");
                            b.AutoSize=true;b.Padding=new Padding(Px(8),Px(5),Px(8),Px(5));
                            b.Click+=async delegate{
                                if(!bar.Enabled||i!=list.SelectedIndex)return;
                                list.Enabled=bar.Enabled=false;
                                try{
                                    var reply=await bridge.Call("decide",new {session=item.session,reviewId=item.id,decision=choice,challenge=data.challenge});
                                    if(!disposed)Note(reply.reply);
                                    if(!win.IsDisposed)win.Close();
                                }catch(Exception error){if(!win.IsDisposed)detail.Text=error.Message+" 请关闭后再核对。";}
                            };
                            bar.Controls.Add(b);
                        };
                        addButton(later?"执行此文件操作":"仅本次允许",later?"resume":"approve");
                        addButton(later?"放弃":"拒绝",later?"dismiss":"deny");
                        if(!later&&data.recoverable)addButton("稍后处理","defer");
                    }catch(Exception error){if(!win.IsDisposed&&i==list.SelectedIndex)detail.Text=error.Message;}
                };
                list.SelectedIndex=0;
            }catch(Exception error){if(!win.IsDisposed)detail.Text=error.Message;}
        }
        void Inspect() {
            if(ownerPending>0){ReviewOwner();return;}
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
            models.Enabled=!value&&!peerBusy;
            attach.Enabled=CanAttach;
            inspectFiles.Enabled=removeFile.Enabled=suggest.Enabled=!value;
            context.Enabled=!value;
            execute.Enabled=!value&&!peerBusy&&quoteId==null&&!HasFiles;
            submit.Enabled=(!value&&!peerBusy)||(requestId!=null&&!cancelling&&!executing);
            submit.Text=receipt!=null&&requestId==null?"核对":executing?"执行中":requestId!=null?(cancelling?"停止中":"停止"):"发送";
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
            history.Sync(d.messages??new PetItem[0]);
        }
        void Fill(PetChoice box,IEnumerable<Option> items,string selected,string fallback) {
            box.Clear();
            box.Text=fallback;
            foreach(var item in items) {
                string key=item.key;
                var text=item.text;
                bool match=key==selected;
                if(match)box.Text=text;
                box.Add(item.detail??text,match,()=>{
                    if(box==sessions){if(key!=current)SelectSession(key);}
                    else SelectModel(key);
                });
            }
            box.Invalidate();
        }
        async Task Catalog() {
            var d=await bridge.Call("models",new {session=current});
            if(disposed)return;
            catalog=d;Arrange();
            var choices=new List<Option> { new Option {key="",text="跟随实例主模型"} };
            choices.AddRange((d.items??new PetItem[0]).Select(m=>new Option{key=m.name,text=m.name+" · "+m.model}));
            Fill(models,choices,d.current??"","在控制台配置模型");
        }
        async Task Sessions() {
            var d=await bridge.Call("sessions");
            if(disposed)return;
            Fill(sessions,(d.items??new PetItem[0]).Select(m=>new Option{key=m.id,detail=m.title+"   "+m.detail,text=String.IsNullOrWhiteSpace(m.title)?m.id:m.title}),
                current,current=="pet"?"桌宠会话":"新会话 · "+current.Substring(0,Math.Min(10,current.Length)));
        }
        async Task LoadConversation() {
            Note("正在读取会话…");
            var d=await bridge.Call("history",new {session=current});
            if(disposed)return;
            Render(d);
            if(d.hasSetup||setup!=null)await RefreshSetup();
            revision=d.boot+":"+d.rev;
            peerBusy=d.busy;
            readRev=d.rev;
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
                if(quoteId!=null)quotes[current]=quoteId;else quotes.Remove(current);
                if(HasFiles)fileDrafts[current]=files;else fileDrafts.Remove(current);
                if(receipt!=null)checks[current]=receipt;else checks.Remove(current);
                ClearCard();
                current=id;catalog=null;
                checks.TryGetValue(current,out receipt);
                copyId=taskId=approvalId=null;
                ack=readRev=0;
                quotes.TryGetValue(id,out quoteId);
                if(!fileDrafts.TryGetValue(id,out files))files=new List<PetFile>();
                fileDrafts.Remove(id);
                ContextBar();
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
                var result=await bridge.Call("model",new {session=current,name,requestId=Guid.NewGuid().ToString("N")});
                if(disposed)return;
                // Model picker and typed commands share one persisted transcript.
                await LoadConversation();
                if(disposed)return;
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
        async Task CheckFailedSend(string prompt,Exception e) {
                if(disposed)return;
                history.ReplaceLast((String.IsNullOrEmpty(replySoFar)?"":replySoFar+"\n")+
                    (cancelling?"[已请求停止]":"[未获取完整回复]"));
                if(!cancelling){
                    receipt=requestId;
                    if(draft.TextLength==0)draft.Text=prompt;
                    try{
                        var outcome=await bridge.Call("receipt",new {session=current,requestId});
                        if(disposed)return;
                        if(outcome.state=="failed"||outcome.state=="done"){
                            await LoadConversation();
                            if(disposed)return;
                            receipt=null;
                            if(outcome.state=="done"){
                                if(draft.Text==prompt)draft.Clear();
                                files.Clear();quoteId=copyId=copyText=null;ContextBar();
                                Note("已核实送达，未重复发送。");return;
                            }
                            Note("发送失败。草稿已保留，点发送可重试。",true);return;
                        }
                    }catch{ /* Keep uncertain receipts for manual review. */ }
                }
                Fault(e);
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
            if(busy||peerBusy||(prompt.Length==0&&!HasFiles&&receipt==null))return;
            if(receipt!=null){
                Lock(true);
                try{
                    var prior=await bridge.Call("receipt",new {session=current,requestId=receipt});
                    if(prior.state=="done"){await LoadConversation();Note("已送达，未重复发送。");}
                    else if(prior.state=="failed"){await LoadConversation();Note("发送失败。草稿已保留，点发送可重试。",true);}
                    else if(prior.state=="missing")Note("服务未接收，请核对后再发送。");
                    else {
                        if(MessageBox.Show(this,"上次请求可能已生效。请到网页核对回执。已核对并结束跟踪？本次不会重发。",Text,MessageBoxButtons.YesNo,MessageBoxIcon.Warning,MessageBoxDefaultButton.Button2)!=DialogResult.Yes)return;
                        Note("已结束跟踪，未重发。");
                    }
                    receipt=null;
                }catch(Exception error){Fault(error);}
                finally{Lock(false);}
                return;
            }
            object[] attachment;
            try{
                if(HasFiles&&(!SupportsFiles()||!ReviewFiles(true)))return;
                if(disposed||peerBusy||busy)return;
                attachment=PetFile.Pack(files);
            }catch(Exception e){FileError(e);return;}
            if(prompt.Length==0)prompt=FilePrompt;
            executing=execute.Checked&&quoteId==null&&!HasFiles;
            execute.Checked=false;
            string draftId=!HasFiles&&quoteId==null&&!executing&&copyText==draft.Text?copyId:null;
            requestId=Guid.NewGuid().ToString("N");replySoFar="";
            owner.Thinking(true);
            Lock(true);
            draft.Clear();
            drafts.Remove(current);
            history.BeginPrompt(prompt,!HasFiles&&quoteId==null&&!executing);
            history.Add("",false);

            Note(executing?"正在执行，需要确认时请点上方提示":"正在生成…");
            if(!executing)progress.Start();
            try {
                Exception failure=null;
                try {
                    var result=await bridge.Call("send",new {session=current,prompt,requestId,draftId,execute=executing,quote=quoteId,attachment,attachmentModel=HasFiles?catalog.current+"|"+catalog.model:null});
                    if(disposed)return;
                    copyId=copyText=null;
                    files.Clear();quoteId=null;ContextBar();
                    history.ReplaceLast(result.reply);
                    try{await LoadConversation();}catch{ /* Keep the final bubble when the history refresh fails. */ }
                    Note("Enter 发送 · Shift + Enter 换行");
                }catch(Exception error){failure=error;}
                if(failure!=null)await CheckFailedSend(prompt,failure);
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
                ClearCard();
                progress.Dispose();
                if(face.Image!=null)face.Image.Dispose();
                regular.Dispose();small.Dispose();bold.Dispose();title.Dispose();
            }
            base.Dispose(disposing);
        }
    }
}

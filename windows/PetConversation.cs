// SPDX-License-Identifier: MIT
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Text;
using System.Linq;
using System.Windows.Forms;

namespace OpenCoT {
    static class PetStyle {
        internal static readonly Color Ink=Color.FromArgb(25,51,59), Mint=Color.FromArgb(0,112,98),
            Muted=Color.FromArgb(81,106,115),Soft=Color.FromArgb(231,245,241),Surface=Color.FromArgb(244,248,248);
        internal static void Box(Graphics g,RectangleF r,float radius,Color fill,Color edge) {
            if(r.Width<=1||r.Height<=1)return;
            using(var p=new GraphicsPath()){
                var d=Math.Min(radius*2,Math.Min(r.Width,r.Height));
                p.AddArc(r.X,r.Y,d,d,180,90);p.AddArc(r.Right-d,r.Y,d,d,270,90);
                p.AddArc(r.Right-d,r.Bottom-d,d,d,0,90);p.AddArc(r.X,r.Bottom-d,d,d,90,90);
                p.CloseFigure();
                using(var b=new SolidBrush(fill))g.FillPath(b,p);
                if(!edge.IsEmpty)using(var pen=new Pen(edge,1))g.DrawPath(pen,p);
            }
        }
        internal static void Text(Graphics g,string text,Font font,Color color,RectangleF r,bool center=false) {
            using(var f=new StringFormat { Alignment=center?StringAlignment.Center:StringAlignment.Near,LineAlignment=StringAlignment.Center,
                Trimming=StringTrimming.EllipsisCharacter,FormatFlags=StringFormatFlags.NoWrap })
            using(var brush=new SolidBrush(color))g.DrawString(text??"",font,brush,r,f);
        }
    }

    internal class PetButton : Button {
        bool hover;
        protected virtual bool IsChoice {get{return false;}}
        internal PetButton() {
            UseVisualStyleBackColor=false;UseMnemonic=false;
            FlatStyle=FlatStyle.Flat;
            FlatAppearance.BorderSize=0;
            BackColor=PetStyle.Soft;ForeColor=PetStyle.Mint;
            Cursor=Cursors.Hand;
            DoubleBuffered=true;
        }
        protected override void OnMouseEnter(EventArgs e){base.OnMouseEnter(e);hover=true;Invalidate();}
        protected override void OnMouseLeave(EventArgs e){base.OnMouseLeave(e);hover=false;Invalidate();}
        protected override void OnPaint(PaintEventArgs e){
            var g=e.Graphics;
            g.SmoothingMode=SmoothingMode.AntiAlias;
            g.TextRenderingHint=TextRenderingHint.ClearTypeGridFit;
            g.Clear(Parent==null?Color.White:Parent.BackColor);
            float z=g.DpiX/96;
            Color bg=hover&&Enabled?Color.FromArgb((int)(BackColor.R*.91),(int)(BackColor.G*.94),(int)(BackColor.B*.94)):BackColor;
            var edge=IsChoice?Color.FromArgb(215,228,229):Color.Empty;
            if(Focused&&ShowFocusCues)edge=PetStyle.Mint;
            PetStyle.Box(g,new RectangleF(.5f,.5f,Width-1,Height-1),7*z,bg,edge);
            var color=Enabled||!IsChoice?ForeColor:PetStyle.Muted;
            if(IsChoice){
                PetStyle.Text(g,Text,Font,color,new RectangleF(10*z,0,Width-34*z,Height));
                float x=Width-15*z,y=Height*.5f;
                using(var p=new Pen(PetStyle.Muted,1.55f*z){StartCap=LineCap.Round,EndCap=LineCap.Round})
                    g.DrawLines(p,new[]{new PointF(x-3.4f*z,y-1.7f*z),new PointF(x,y+1.7f*z),new PointF(x+3.4f*z,y-1.7f*z)});
            }else PetStyle.Text(g,Text,Font,color,new RectangleF(3,0,Width-6,Height),true);
        }
    }
    internal sealed class PetChoice : PetButton {
        readonly ContextMenuStrip popup=new ContextMenuStrip();
        internal int Count {get{return popup.Items.Count;}}
        protected override bool IsChoice {get{return true;}}
        internal PetChoice(string name) {
            AccessibleName=Name=name;
            BackColor=Color.White;ForeColor=PetStyle.Ink;
        }
        internal void Clear(){popup.Close();while(popup.Items.Count>0)popup.Items[0].Dispose();Text="";}
        internal void Add(string label,bool selected,Action pick) {
            var item=new ToolStripMenuItem(label.Replace("&","&&"),null,(s,e)=>pick()){Checked=selected};
            popup.Items.Add(item);
        }
        protected override void OnClick(EventArgs e) {
            base.OnClick(e);
            if(popup.Items.Count>0)popup.Show(this,new Point(0,Height));
        }
        protected override void Dispose(bool disposing){if(disposing)popup.Dispose();base.Dispose(disposing);}
    }

    // Retain a native text fallback when WebView2 is unavailable.
    internal sealed partial class PetConversation : Control {
        sealed class Blurb {
            internal string Text;
            internal bool Mine,Expanded;
            internal string Retry;
            internal string Id,TaskId,Kind;
            internal object Task;
            internal string[] Choices;
            internal bool Long {get{return Text.Length>760||Text.Split('\n').Length>18||Text.Contains("|---");}}
            internal string Display {get{
                if(String.IsNullOrEmpty(Text))return "正在思考…";
                string value=!Expanded&&Long?String.Join("\n",Text.Substring(0,Math.Min(Text.Length,290)).Split('\n').Take(8))+"…\n点按展开全文":Text;
                if(Choices!=null)value+="\n点按选择回答  ›";
                if(TaskId!=null)value+="\n右键查看任务回执  ›";
                return value;
            }}
            internal RectangleF Bounds;
        }
        readonly List<Blurb> messages=new List<Blurb>();
        readonly VScrollBar bar=new VScrollBar{Visible=false};
        readonly ContextMenuStrip popup=new ContextMenuStrip();
        readonly Font greeting=new Font("Microsoft YaHei UI",14,FontStyle.Bold);
        readonly Font description=new Font("Microsoft YaHei UI",9);
        readonly StringFormat flow=new StringFormat{Trimming=StringTrimming.None,FormatFlags=StringFormatFlags.MeasureTrailingSpaces};
        Image avatar;
        Blurb anchor;
        float offset;
        int unseen;
        readonly PetButton jump=new PetButton{Visible=false,AccessibleName="回到最新消息"};
        internal Action<string,string> Quote,Open,Answer;
        internal bool AtEnd {get{return ReaderReady?readerTail:!layout&&bar.Value>=Math.Max(0,bar.Maximum-bar.LargeChange-9);}}
        internal event Action ReachedEnd;
        internal void Sync(PetItem[] rows){
            bool follow=end||messages.Count==0||AtEnd;
            var old=messages.Where(x=>x.Id!=null).ToDictionary(x=>x.Id);
            if(!follow){
                anchor=messages.FirstOrDefault(m=>m.Bounds.Bottom>bar.Value&&m.Id!=null);
                if(anchor!=null)offset=anchor.Bounds.Top-bar.Value;
                unseen+=rows.Count(m=>m.id!=null&&!old.ContainsKey(m.id));
            }
            messages.Clear();
            foreach(var m in rows){
                Blurb item;
                if(m.id==null||!old.TryGetValue(m.id,out item))item=new Blurb{Id=m.id};
                item.Retry=m.retry;
                item.Mine=m.role=="user";item.Text=m.text??"";item.Choices=m.choices;item.TaskId=m.taskId;item.Kind=m.kind;item.Task=m.task;
                messages.Add(item);
            }
            end=follow;layout=true;Invalidate();RefreshReader(false);
        }
        void UpdateJump(){
            if(AtEnd){unseen=0;if(ReachedEnd!=null)ReachedEnd();}
            jump.Text=unseen>0?"↓ "+unseen+" 条新消息":"↓ 回到最新";
            jump.Visible=!AtEnd&&messages.Count>0;
        }
        bool layout=true,end=true;
        readonly string title;
        float z;
        internal string MessageText{get{return String.Join("\n",messages.Select(m=>m.Text));}}
        internal PetConversation(string name) {
            AccessibleName="消息记录";
            Name="history";title=name;
            DoubleBuffered=true;
            ResizeRedraw=true;
            SetStyle(ControlStyles.Selectable,true);
            TabStop=true;
            BackColor=PetStyle.Surface;
            bar.ValueChanged+=(s,e)=>{Invalidate();if(!layout)UpdateJump();};
            jump.Click+=(s,e)=>{bar.Value=Math.Max(0,bar.Maximum-bar.LargeChange+1);UpdateJump();};
            Controls.Add(jump);
            Controls.Add(bar);
        }
        internal void Portrait(Image image) {avatar=image;SetPortrait(image);Invalidate();}
        internal void ClearMessages(){jump.Hide();anchor=null;unseen=0;messages.Clear();layout=end=true;Invalidate();RefreshReader(true);}
        internal void BeginPrompt(string text,bool plain) {
            var last=messages.LastOrDefault();
            if(plain&&last!=null&&last.Mine&&last.Retry==text){
                messages.RemoveAt(messages.Count-1);
            }
            Add(text,true);
        }
        internal void Add(string text,bool mine) {
            messages.Add(new Blurb{Text=text??"",Mine=mine});
            layout=end=true;Invalidate();RefreshReader(true);
        }
        internal void ReplaceLast(string text) {
            if(messages.Count==0)return;
            messages[messages.Count-1].Text=text??"";
            end=bar.Value>=Math.Max(0,bar.Maximum-bar.LargeChange-10);
            layout=true;Invalidate();RefreshReader(false);
        }
        void Arrange(Graphics g) {
            z=g.DpiX/96;
            float y=16*z,max=Math.Max(80*z,Width-104*z);
            foreach(var m in messages){
                var size=g.MeasureString(m.Display,Font,(int)max,flow);
                float w=Math.Min(max,(float)Math.Ceiling(size.Width)+1)+27*z;
                float h=(float)Math.Ceiling(size.Height)+18*z;
                float x=m.Mine?Width-w-28*z:58*z;
                m.Bounds=new RectangleF(x,y,w,h);
                y+=h+13*z;
            }
            int hgt=Math.Max(1,Height);
            bar.SetBounds(Math.Max(0,Width-SystemInformation.VerticalScrollBarWidth),0,SystemInformation.VerticalScrollBarWidth,hgt);
            bar.Visible=y>hgt;
            bar.LargeChange=hgt;
            bar.SmallChange=24;
            bar.Maximum=(int)Math.Ceiling(y);
            int limit=Math.Max(0,bar.Maximum-hgt+1);
            int scroll=anchor!=null&&messages.Contains(anchor)?(int)Math.Round(anchor.Bounds.Top-offset):bar.Value;
            bar.Value=end?limit:Math.Max(0,Math.Min(limit,scroll));
            jump.SetBounds((Width-(int)(122*z))/2,Math.Max(0,Height-(int)(39*z)),(int)(122*z),(int)(31*z));
            anchor=null;layout=end=false;UpdateJump();
        }
        protected override void OnResize(EventArgs e) {base.OnResize(e);layout=true;}
        protected override void OnMouseWheel(MouseEventArgs e) {
            base.OnMouseWheel(e);
            bar.Value=Math.Max(0,Math.Min(bar.Maximum-bar.LargeChange+1,bar.Value-e.Delta/2));
        }
        protected override void OnKeyDown(KeyEventArgs e) {
            if(e.KeyCode==Keys.PageUp||e.KeyCode==Keys.PageDown)
                bar.Value=Math.Max(0,Math.Min(bar.Maximum-bar.LargeChange+1,bar.Value+(e.KeyCode==Keys.PageUp?-Height:Height)));
            base.OnKeyDown(e);
        }
        protected override void OnMouseUp(MouseEventArgs e) {
            base.OnMouseUp(e);
            if(e.Button!=MouseButtons.Right&&e.Button!=MouseButtons.Left)return;
            var m=messages.FirstOrDefault(v=>v.Bounds.Contains(e.X,e.Y+bar.Value));
            if(m==null||String.IsNullOrEmpty(m.Text))return;
            string text=m.Text;
            while(popup.Items.Count>0)popup.Items[0].Dispose();
            if(e.Button==MouseButtons.Left&&m.Choices==null){
                if(m.Long){anchor=m;offset=Math.Max(0,m.Bounds.Top-bar.Value);m.Expanded=!m.Expanded;layout=true;Invalidate();}
                return;
            }
            if(m.Choices!=null&&Answer!=null){
                foreach(var option in m.Choices){
                    string answer=option;
                    popup.Items.Add(answer.Replace("&","&&"),null,(s,a)=>Answer(m.Id,answer));
                }
                popup.Items.Add("自己填写",null,(s,a)=>Answer(m.Id,""));
                popup.Items.Add(new ToolStripSeparator());
            }
            if(m.Id!=null&&Quote!=null)popup.Items.Add("引用回复",null,(s,a)=>Quote(m.Id,text));
            if(m.Id!=null&&Open!=null)popup.Items.Add("到网页看这条",null,(s,a)=>Open(m.Id,null));
            if(m.TaskId!=null&&Open!=null)popup.Items.Add("查看任务回执",null,(s,a)=>Open(m.Id,m.TaskId));
            popup.Items.Add("复制内容",null,(from,item)=>{
                try {Clipboard.SetText(text);}
                catch(System.Runtime.InteropServices.ExternalException){System.Media.SystemSounds.Beep.Play();}
            });
            popup.Show(this,e.Location);
        }
        protected override void OnPaint(PaintEventArgs e) {
            if(ReaderReady)return;
            var g=e.Graphics;
            g.SmoothingMode=SmoothingMode.AntiAlias;
            g.TextRenderingHint=TextRenderingHint.ClearTypeGridFit;
            if(layout)Arrange(g);
            if(messages.Count==0) {
                float s=Math.Min(108*z,Math.Max(24*z,Height-78*z));
                float y=Math.Max(0,(Height-s-66*z)*.47f);
                if(avatar!=null)g.DrawImage(avatar,(Width-s)/2,y,s,s);
                y+=s+7*z;
                PetStyle.Text(g,"你好，我是"+title,greeting,PetStyle.Ink,new RectangleF(15*z,y,Width-30*z,30*z),true);
                PetStyle.Text(g,"今天想聊点什么？",description,PetStyle.Muted,new RectangleF(6*z,y+32*z,Width-12*z,25*z),true);
                return;
            }
            var snapshot=g.Save();
            g.TranslateTransform(0,-bar.Value);
            foreach(var m in messages){
                var r=m.Bounds;
                if(r.Bottom<bar.Value||r.Top>bar.Value+Height)continue;
                if(!m.Mine&&avatar!=null)g.DrawImage(avatar,14*z,r.Top-1*z,36*z,36*z);
                PetStyle.Box(g,r,13*z,m.Mine?PetStyle.Mint:Color.White,m.Mine?Color.Empty:Color.FromArgb(224,234,235));
                var box=new RectangleF(r.Left+13*z,r.Top+9*z,r.Width-24*z,r.Height-12*z);
                using(var brush=new SolidBrush(m.Mine?Color.White:PetStyle.Ink))
                    g.DrawString(m.Display,Font,brush,box,flow);
            }
            g.Restore(snapshot);
        }
        protected override void Dispose(bool disposing) {
            if(disposing){popup.Dispose();flow.Dispose();greeting.Dispose();description.Dispose();}
            base.Dispose(disposing);
        }
    }
}

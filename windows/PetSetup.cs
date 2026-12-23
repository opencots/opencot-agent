// SPDX-License-Identifier: MIT
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace OpenCoT {
    internal sealed class SetupField {
        public string label {get;set;}
        public string key {get;set;}
        public string op {get;set;}
        public bool secret {get;set;}
    }
    internal sealed class SetupCard {
        public string title {get;set;}
        public string state {get;set;}
        public string proof {get;set;}
        public string text {get;set;}
        public long expires {get;set;}
        public string[] qr {get;set;}
        public SetupField[] fields {get;set;}
        public SetupField[] buttons {get;set;}
    }

    internal sealed partial class PetChat {
        readonly Panel setupPane=new Panel{Visible=false,AutoScroll=true,AccessibleName="插件与渠道配置",BackColor=Color.FromArgb(239,250,247)};
        readonly Dictionary<string,TextBox> setupValues=new Dictionary<string,TextBox>();
        SetupCard setup;
        PictureBox code;
        Label setupInfo,setupTime;
        int setupNumber;
        bool setupWriting,readingCard;

        void ClearCard(){
            setupNumber++;
            setupWriting=readingCard=false;
            setup=null;
            setupPane.Visible=false;
            if(code!=null&&code.Image!=null){code.Image.Dispose();code.Image=null;}
            code=null;
            setupValues.Clear();
            while(setupPane.Controls.Count>0)setupPane.Controls[0].Dispose();
        }
        Label CardLabel(string text,Font font) {
            var label=new Label{Text=text,UseMnemonic=false,ForeColor=ink,Font=font,AutoEllipsis=true,TextAlign=ContentAlignment.MiddleLeft};
            setupPane.Controls.Add(label);
            return label;
        }
        static Bitmap CodeImage(string[] rows,int max){
            int scale=Math.Max(1,max/(rows.Length+8)),size=(rows.Length+8)*scale;
            var bitmap=new Bitmap(size,size);
            using(var g=Graphics.FromImage(bitmap)){
                g.Clear(Color.White);
                for(int y=0;y<rows.Length;y++)for(int x=0;x<rows[y].Length;x++)
                    if(rows[y][x]=='1')g.FillRectangle(Brushes.Black,(x+4)*scale,(y+4)*scale,scale,scale);
            }
            return bitmap;
        }
        void DrawCard(SetupCard next){
            if(disposed)return;
            if(next==null){if(setup!=null){ClearCard();Arrange();}return;}
            if(setup==null||setup.proof!=next.proof){
                ClearCard();
                setup=next;
                setupPane.SuspendLayout();
                setupPane.Enabled=true;
                CardLabel(next.title,bold).Name="setupHeading";
                setupTime=CardLabel("",small);
                setupTime.TextAlign=ContentAlignment.MiddleRight;
                setupTime.ForeColor=mint;
                setupInfo=CardLabel(next.text,regular);
                if(next.qr!=null){
                    code=new PictureBox{Image=CodeImage(next.qr,Px(208)),SizeMode=PictureBoxSizeMode.Normal,AccessibleName="微信本人扫码"};
                    setupPane.Controls.Add(code);
                }
                foreach(var field in next.fields){
                    CardLabel(field.label,small).Name="key_"+field.key;
                    var box=new TextBox{AccessibleName=field.label,MaxLength=field.key=="pin"?12:512,UseSystemPasswordChar=field.secret,Font=regular};
                    setupValues.Add(field.key,box);
                    setupPane.Controls.Add(box);
                }
                foreach(var button in next.buttons){
                    string verb=button.op;
                    var b=Btn(button.label,verb!="cancel"&&verb!="close");
                    b.Name="action_"+verb;
                    b.Font=regular;
                    b.Click+=(s,e)=>SubmitSetup(verb,next.proof);
                    setupPane.Controls.Add(b);
                }
                setupPane.Visible=true;
                setupPane.ResumeLayout();
            }
            setupInfo.Text=next.text;
            var left=Math.Max(0,(next.expires-DateTimeOffset.UtcNow.ToUnixTimeMilliseconds()+999)/1000);
            setupTime.Text=next.state=="working"||next.state=="done"||next.state=="retry"||next.state=="cancelled"?"":String.Format("剩余 {0}:{1:00}",left/60,left%60);
            if(code!=null&&left==0)code.Visible=false;
            Arrange();
        }
        void FitCard(){
            if(setup==null)return;
            int margin=Px(12),w=body.Width-margin*2-SystemInformation.VerticalScrollBarWidth;
            if(w<Px(100))return;
            int y=Px(7);
            var scroll=-setupPane.AutoScrollPosition.Y;
            setupPane.SuspendLayout();
            setupPane.AutoScrollPosition=Point.Empty;
            setupPane.Controls["setupHeading"].SetBounds(margin,y,w-Px(92),Px(23));
            setupTime.SetBounds(margin+w-Px(92),y,Px(92),Px(23));
            y+=Px(25);
            int desc=TextRenderer.MeasureText(setupInfo.Text,regular,new Size(w,0),TextFormatFlags.WordBreak|TextFormatFlags.NoPrefix).Height+Px(6);
            setupInfo.SetBounds(margin,y,w,desc);
            y+=desc;
            if(code!=null){
                code.SetBounds(margin+(w-code.Image.Width)/2,y,code.Image.Width,code.Image.Height);
                y+=code.Height+Px(3);
            }
            foreach(var pair in setupValues){
                setupPane.Controls["key_"+pair.Key].SetBounds(margin,y,Px(118),Px(28));
                pair.Value.SetBounds(margin+Px(120),y+Px(1),w-Px(120),Px(27));
                y+=Px(34);
            }
            int x=margin;
            foreach(var button in setup.buttons){
                var b=setupPane.Controls["action_"+button.op];
                int width=Math.Min(w,Math.Max(Px(65),TextRenderer.MeasureText(button.label,regular).Width+Px(22)));
                if(x+width>w+margin){x=margin;y+=Px(37);}
                b.SetBounds(x,y,width,Px(32));
                x+=width+Px(8);
            }
            int want=y+Px(42),height=Math.Min(body.Height,want);
            setupPane.SetBounds(0,body.Height-height,body.Width,height);
            history.Height=Math.Max(0,setupPane.Top-history.Top);
            setupPane.AutoScrollMinSize=new Size(0,want);
            setupPane.ResumeLayout();
            if(scroll>0)setupPane.AutoScrollPosition=new Point(0,scroll);
        }
        async Task RefreshSetup(){
            if(disposed||readingCard||setupWriting)return;
            string session=current;
            int seq=setupNumber;
            readingCard=true;
            try{
                var data=await bridge.Call("setup-state",new {session});
                if(!disposed&&seq==setupNumber&&current==session)DrawCard(data.card);
            }catch(Exception e){if(!disposed&&seq==setupNumber){DrawCard(null);Fault(e);}}
            finally{if(seq==setupNumber)readingCard=false;}
        }
        async void PollSetup(){await RefreshSetup();}
        async void SubmitSetup(string decision,string challenge){
            if(setupWriting||setup==null||setup.proof!=challenge)return;
            var values=new Dictionary<string,string>();
            if(decision=="fields"||decision=="pin")foreach(var item in setupValues){
                if(String.IsNullOrWhiteSpace(item.Value.Text)){item.Value.Focus();return;}
                values.Add(item.Key,item.Value.Text);
            }
            string session=current;
            int seq=++setupNumber;
            readingCard=false;
            setupWriting=true;
            setupPane.Enabled=false;
            foreach(var item in setupValues.Values)item.Clear();
            setupInfo.Text="正在处理，请稍候…";
            try{
                var result=await bridge.Call("setup-act",new {session,decision,challenge,values});
                if(!disposed&&seq==setupNumber&&current==session)DrawCard(result.card);
            }catch(Exception e){if(!disposed&&seq==setupNumber)Fault(e);}
            finally{
                if(!disposed&&seq==setupNumber){setupWriting=false;setupPane.Enabled=true;PollSetup();}
            }
        }
    }
}

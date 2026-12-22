// SPDX-License-Identifier: MIT
// Original vector ant characters. Everything, including the shadow, is drawn on a
// premultiplied alpha surface so empty pixels pass through to the desktop.
using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;

namespace OpenCoT {
    internal sealed class PetArt {
        internal const int Width = 190, Height = 224;
        internal static readonly string[] Ids = { "weite", "modou", "xiaohe", "huazhi", "mengdie" };
        internal static readonly string[] Names = { "维特", "墨豆", "小禾", "花知", "梦蝶" };
        static readonly int[] Light = { 0xfffdf6, 0x54526a, 0xfffdf4, 0xffc57b, 0xeee2ff };
        static readonly int[] Dark = { 0xf1dac6, 0x292638, 0xe8ead4, 0xf17c45, 0xb49bee };
        static readonly int[] Accent = { 0x17ac9b, 0xffad52, 0x81be50, 0xf75d7e, 0x8860d7 };
        static readonly int[] Ink = { 0x503d42, 0x28213b, 0x374b3a, 0x673632, 0x493367 };
        static Color C(int argb) { return Color.FromArgb(unchecked((int)0xff000000)|argb); }
        static Color A(int alpha,int rgb) { return Color.FromArgb(alpha,C(rgb)); }
        static readonly Color white = C(0xffffff), gold = C(0xffcf57);
        readonly Color light, dark, accent, ink;
        readonly Graphics g;
        readonly int kind;
        readonly double time;
        readonly string state;
        readonly bool held, hover;
        internal static int Index(string id) { return Math.Max(0, Array.IndexOf(Ids, id)); }

        PetArt(Graphics draw, string role, string status, double seconds, bool drag, bool focus) {
            g = draw;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            kind = Index(role);
            light = C(Light[kind]); dark = C(Dark[kind]); ink = C(Ink[kind]); accent = C(Accent[kind]);
            time = seconds; state = status; held = drag; hover = focus;
        }
        static Pen Stroke(Color color,float width) {
            return new Pen(color,width) { StartCap=LineCap.Round,EndCap=LineCap.Round,LineJoin=LineJoin.Round };
        }
        void Oval(Color color,float x,float y,float w,float h,float line=0) {
            using(var b = new SolidBrush(color)) g.FillEllipse(b,x-w/2,y-h/2,w,h);
            if(line>0) using(var p=Stroke(ink,line)) g.DrawEllipse(p,x-w/2,y-h/2,w,h);
        }
        void Paint(GraphicsPath path,Color a,Color b,float stroke=2.5f) {
            var r=path.GetBounds();
            r.Inflate(1,1);
            using(var brush = new LinearGradientBrush(r,a,b,78f)) g.FillPath(brush,path);
            if(stroke>0) using(var p=Stroke(ink,stroke)) g.DrawPath(p,path);
        }
        void Shape(Color a,Color b,float stroke,params float[] xy) {
            var pts=new PointF[xy.Length/2];
            for(int i=0;i<pts.Length;i++) pts[i]=new PointF(xy[2*i],xy[2*i+1]);
            using(var path=new GraphicsPath()) {
                path.AddBeziers(pts); path.CloseFigure(); Paint(path,a,b,stroke);
            }
        }
        void Arc(Color color,float width,float x,float y,float w,float h,float from,float sweep) {
            using(var p=Stroke(color,width)) g.DrawArc(p,x,y,w,h,from,sweep);
        }
        void Flower(float x,float y,float size) {
            var snap=g.Save();
            g.TranslateTransform(x,y); g.ScaleTransform(size,size);
            for(int i=0;i<5;i++) {
                Oval(C(0xff7793),0,-7,9.5f,12,1.1f); g.RotateTransform(72);
            }
            Oval(gold,0,0,11,11,1.4f); Oval(white,-2,-2,3,3);
            g.Restore(snap);
        }
        void Star(float x,float y,float size,float angle,Color color) {
            var snap=g.Save(); g.TranslateTransform(x,y); g.RotateTransform(angle);
            var points=new PointF[10];
            for(int i=0;i<10;i++){
                double a=i*Math.PI/5-Math.PI/2;
                float r=(i%2==0?1f:.54f)*size;
                points[i]=new PointF((float)Math.Cos(a)*r,(float)Math.Sin(a)*r);
            }
            using(var b=new SolidBrush(color))g.FillPolygon(b,points);
            using(var p=Stroke(ink,size*.12f))g.DrawPolygon(p,points);
            g.Restore(snap);
        }
        // Paired, elbowed antennae sweep independently when the ant is curious.
        void Antenna(int side) {
            float wave=(float)Math.Sin(time*(state=="thinking"?6:3)+side);
            float bend=side*(27+3*wave), end=side*(44+2*wave);
            float high=-55+(hover?-3:0)+wave*3;
            foreach(float width in new float[]{6.2f,4f})using(var p=Stroke(width>4?A(162,0xfffaf1):ink,width)) {
                g.DrawBezier(p,side*14,-21,side*16,-35,side*19,-48,bend,high);
                g.DrawBezier(p,bend,high,side*31,high-3,side*38,high-1,end,high+4);
            }
            Oval(A(160,0xffffff),end,high+4,17,18);
            Oval(ink,end,high+4,15,16);
            Oval(accent,end,high+3,10,11);
            Oval(white,end-1.7f,high+1,3.5f,3.5f);
        }
        void Leg(float x,float y,float kneeX,float kneeY,float footX,float footY,bool arm) {
            foreach(float width in new float[]{7.6f,5.3f})using(var p=Stroke(width>6?A(148,0xfffaf1):ink,width)) {
                g.DrawLine(p,x,y,kneeX,kneeY);
                g.DrawLine(p,kneeX,kneeY,footX,footY);
            }
            Oval(ink,kneeX,kneeY,6.1f,6.1f);
            if(arm) {
                Oval(dark,footX,footY,13,14,2.6f);
                Oval(A(165,0xffffff),footX-2,footY-2,5,4);
            } else {
                Oval(A(145,0xffffff),footX+(footX<0?-3:3),footY,19,11);
                Oval(ink,footX+(footX<0?-3:3),footY,17,9);
                Oval(A(120,0xffffff),footX-1,footY-2,6,2);
            }
        }
        void Eye(bool left) {
            var snap=g.Save();
            g.TranslateTransform(left?-21:21,4);
            Color pupil=kind==1?C(0xffedcd):ink;
            if(state=="done"||hover&&!held&&left&&time%3<.5)Arc(pupil,3.6f,-6,-3,12,11,190,160);
            else if(time%4.2<.13)Arc(pupil,3,-5,-4,10,8,35,110);
            else {
                Oval(pupil,0,0,10.6f,14);
                Oval(kind==1?dark:white,-1.4f,-3,3.6f,4);
                Oval(kind==1?C(0xdf8f36):C(0xa3766d),1.7f,3.3f,3,2.6f);
            }
            g.Restore(snap);
        }
        void Body() {
            float pulse=(float)Math.Sin(time*3.2);
            // A raised gaster, two curved segment lines and a narrow petiole.
            var back=g.Save();
            g.TranslateTransform(51,32);
            g.RotateTransform(-24+4*pulse);
            Shape(light,dark,2.8f, -30,0,-29,-23,7,-33,31,-10,
                  42,2,20,29,-5,24,-20,22,-30,14,-30,0);
            using(var p=Stroke(A(95,Ink[kind]),2.5f)){
                g.DrawBezier(p,-12,-19,1,-9,1,11,-11,21);
                g.DrawBezier(p,8,-22,22,-11,22,9,9,21);
            }
            Oval(A(164,0xffffff),5,-13,17,6);
            Oval(A(140,0xffffff),18,-8,5,4);
            g.Restore(back);
            Shape(dark,ink,2, -3,40,12,36,18,32,24,41,22,53,13,47,-3,49);
            Oval(dark,13,42,13,12,2.3f);
            // The three pairs of jointed limbs all originate on the thorax.
            float kick=held?6*pulse:0;
            Leg(-15,48,-25,58,-25-kick,71,false);
            Leg(-5,48,8,58,10+kick,71,false);
            Leg(-20,42,-44,46,-52,61+kick,false);
            Leg(1,42,29,48,37,62-kick,false);
            Oval(dark,-10,39,36,39,2.8f);
            Oval(light,-12,38,27,28);
            Shape(accent,C(0x204555),2,-30,22,-23,17,5,17,10,22,11,37,-30,38,-30,22);
            if(kind==0)Star(-10,38,10,4,gold);
            if(kind==1) {
                using(var p=Stroke(gold,3)){
                    g.DrawLine(p,-10,36,-10,45);g.DrawLine(p,-10,36,-3,34);
                }
                Oval(gold,-14,45,10,7);
            }
            if(kind==2)Oval(gold,-10,39,12,12,1.8f);
            if(kind==3)Flower(-10,38,.7f);
            if(kind==4)Star(-10,38,9,12,C(0xffefa5));
            bool wave=hover||held||state=="done";
            Leg(-24,33,-49,33,wave?-70+pulse*5:-61,wave?11+pulse*3:20,true);
            Leg(5,32,24,32,34,19+2*pulse,true);
        }
        void Head() {
            Antenna(-1); Antenna(1);
            Shape(light,dark,3,-47,4,-47,-17,-31,-34,0,-34,
                  31,-34,47,-17,47,4,47,44,-47,44,-47,4);
            Oval(A(110,0xffffff),-8,-25,24,6);
            Oval(A(110,0xffffff),9,-24,5,4);
            if(kind==0)Star(-34,-20,10,-12,gold);
            if(kind==1) {
                Arc(ink,7,-47,-39,94,88,176,187);
                Arc(accent,3,-47,-39,94,88,202,136);
                for(int i=-1;i<=1;i+=2){
                    Oval(accent,i*47,5,16,30,2.6f);
                    Oval(C(0xffdf90),i*49,3,5,16);
                }
            }
            if(kind==2) {
                Shape(C(0xbde368),accent,1.8f,0,-30,-10,-29,-16,-36,-16,-44,-5,-44,-1,-39,0,-30);
                Shape(C(0xe1f282),accent,1.8f,0,-30,0,-41,7,-48,17,-48,17,-36,10,-30,0,-30);
            }
            if(kind==3)Flower(32,-21,1.02f);
            if(kind==4) {
                Oval(gold,-28,-19,18,18,1.5f);
                Oval(light,-24,-23,14,14);
                Star(-17,-15,5,11,gold);
            }
            Oval(A(145,0xff908b),-31,14,13,7);Oval(A(145,0xff908b),31,14,13,7);
            Eye(true);Eye(false);
            Color face=kind==1?white:ink;
            if(held)Oval(face,0,13,7,8);
            else Arc(face,2.5f,-7,4,14,12,18,144);
        }
        static void Caption(Graphics g,RectangleF rect,string text,Color dot,float size) {
            using(var path=new GraphicsPath()){
                float d=rect.Height;
                path.AddArc(rect.X,rect.Y,d,d,90,180);path.AddArc(rect.Right-d,rect.Y,d,d,270,180);path.CloseFigure();
                using(var b=new SolidBrush(A(235,0x172c37)))g.FillPath(b,path);
                using(var p=Stroke(A(145,0xffffff),1))g.DrawPath(p,path);
            }
            if(dot.A!=0) {
                using(var b=new SolidBrush(dot))g.FillEllipse(b,rect.X+10,rect.Y+rect.Height/2-3,6,6);
                rect.X+=12;rect.Width-=12;
            }
            rect.X+=6;rect.Width-=12;
            using(var font=new Font("Microsoft YaHei UI",size,FontStyle.Bold,GraphicsUnit.Pixel))
            using(var sf=new StringFormat{Alignment=StringAlignment.Center,LineAlignment=StringAlignment.Center,Trimming=StringTrimming.EllipsisCharacter,FormatFlags=StringFormatFlags.NoWrap}){
                g.DrawString(text,font,Brushes.White,rect,sf);
            }
        }
        internal static Bitmap Frame(float scale,string id,string label,string state,double time,bool held,bool hover,string bubble) {
            int w=(int)Math.Ceiling(scale*Width), h=(int)Math.Ceiling(scale*Height);
            var frame=new Bitmap(w,h,PixelFormat.Format32bppPArgb);
            using(var g=Graphics.FromImage(frame)) {
                var art=new PetArt(g,id,state,time,held,hover);
                g.ScaleTransform(scale,scale);
                double motion=Math.Sin(time*3.2);
                for(int i=0;i<4;i++)art.Oval(A(17+i*3,0x0d162a),95,187,112-i*10,13-i*2);
                var body=g.Save();
                float y=111+(float)(state=="done"?-Math.Abs(motion*10):held?-8:motion*2);
                g.TranslateTransform(95,y);
                if(held)g.RotateTransform(-6);
                art.Body();
                g.TranslateTransform(-13,-9+(float)motion);
                g.RotateTransform((float)(hover&&!held?-6:motion*1.6));
                art.Head();
                g.Restore(body);
                if(state=="thinking")for(int i=0;i<3;i++)art.Oval(art.accent,153+i*11,75+(float)Math.Sin(6*time-i)*3,7,7,1.3f);
                if(state=="approval"||state=="done"||hover){
                    art.Star(24,92,7+(float)motion*2,17,gold);
                    art.Star(162,67,9-(float)motion*2,7,gold);
                }
                Color dot=state=="approval"?gold:state=="offline"?C(0xc6c6cc):state=="thinking"?C(0x9dbaff):C(0x48e8bf);
                int width=Math.Min(174,Math.Max(74,36+label.Length*13));
                Caption(g,new RectangleF((Width-width)/2,196,width,24),label,dot,12);
                if(!String.IsNullOrEmpty(bubble))Caption(g,new RectangleF(3,2,184,29),bubble,Color.Empty,12);
            }
            return frame;
        }
        internal static Bitmap Portrait(string id,int size) {
            var frame=new Bitmap(size,size,PixelFormat.Format32bppPArgb);
            using(var g=Graphics.FromImage(frame)){
                var art=new PetArt(g,id,"ready",1,false,false);
                g.ScaleTransform(size/128f,size/128f);g.TranslateTransform(64,80);
                art.Head();
            }
            return frame;
        }
    }
}

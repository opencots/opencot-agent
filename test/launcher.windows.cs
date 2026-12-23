// SPDX-License-Identifier: MIT
// Compiled by launcher.windows.mjs inside its own disposable application root.
using System;
using System.IO;
using System.Drawing;
using System.Windows.Forms;

namespace OpenCoT {
    static class LauncherTest {
        static void Assert(bool condition,string message) {
            if (!condition) throw new Exception(message);
        }
        static void Reject(Action op) {
            try { op(); }
            catch (ArgumentException) { return; }
            catch (InvalidOperationException) { return; }
            throw new Exception("Expected rejection");
        }
        [STAThread]
        public static void Main(string[] args) {
            if (args.Length == 1 && args[0] == "--prepare-update") {
                Environment.ExitCode = Agent.Main(args);
                return;
            }
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            var root = Path.Combine(Agent.Root,"test home");
            Assert(Agent.DataRoot == root,"unexpected home");
            Assert(InstanceLauncher.List().Length == 1,"empty list");
            var first = InstanceLauncher.Command("create","小秘书");
            string folder = Path.Combine(Agent.Root,"test project 工作目录");
            Directory.CreateDirectory(folder);
            InstanceLauncher.FirstFolder(first.home,folder);
            Assert(File.Exists(Path.Combine(first.home,"workspace-default.json")),"workspace not configured");
            Reject(()=>InstanceLauncher.FirstFolder(first.home,folder));
            var second = InstanceLauncher.Command("create","编程 助手");
            Assert(!first.configured && first.state == "stopped","fresh profile");
            Assert(first.home == Path.Combine(root,"instances","小秘书"),"directory");
            Assert(InstanceLauncher.Command("resolve",second.name).home == second.home,"wrong home");
            Assert(Agent.ProcessInfo("noop",first.home).EnvironmentVariables["OPENCOT_AGENT_HOME"] == first.home,"home env");
            Assert(Agent.ChannelFor(first.home) != Agent.ChannelFor(second.home),"channel collision");
            Assert(Agent.ChannelFor(first.home.ToUpperInvariant()) == Agent.ChannelFor(first.home),"unstable channel");
            Assert(Shortcuts.LoginCommand(second) == "\"" + Application.ExecutablePath + "\" --startup --instance \"编程 助手\"","startup path");
            Reject(()=>InstanceLauncher.Suffix("x\" --startup"));
            Reject(()=>InstanceLauncher.Suffix("..\\another"));
            Reject(()=>InstanceLauncher.Suffix("--open"));
            Reject(()=>InstanceLauncher.Command("create",first.name));
            Reject(()=>new InstanceEntry{name=first.name,home=second.home}.Validate());
            string scratch=Directory.CreateDirectory(Path.Combine(Agent.Root,"links")).FullName;
            Assert(!Shortcuts.Link(scratch,first,null),"unexpected shortcut");
            Assert(Shortcuts.Link(scratch,first,true),"create shortcut");
            Assert(Shortcuts.Link(scratch,first,null),"read shortcut");
            Assert(Shortcuts.Link(scratch,second,true),"second shortcut");
            Assert(!Shortcuts.Link(scratch,first,false),"remove shortcut");
            Assert(Directory.GetFiles(scratch).Length == 1,"collateral deletion");
            Assert(Shortcuts.Link(scratch,second,null),"other shortcut changed");
            Assert(!Shortcuts.Link(scratch,second,false),"remove second shortcut");
            string conflict = Path.Combine(scratch,"OpenCoT Agent - " + first.name + ".lnk");
            File.WriteAllText(conflict,"other user-created item");
            Assert(!Shortcuts.Link(scratch,first,false),"unrelated link");
            Reject(()=>Shortcuts.Link(scratch,first,true));
            Assert(File.ReadAllText(conflict)=="other user-created item","unrelated item changed");
            InstanceLauncher.PetOn(first.home);
            Assert(File.Exists(Path.Combine(first.home,"pet.json")) &&
                !File.Exists(Path.Combine(second.home,"pet.json")),"pet preferences leaked");
            Assert(InstanceLauncher.Command("archive",first.name).archived,"archive");
            Reject(()=>InstanceLauncher.Command("resolve",first.name));
            Assert(InstanceLauncher.List().Length == 3,"archive lost");
            Assert(!InstanceLauncher.Command("restore",first.name).archived,"restore");
            Assert(File.Exists(Path.Combine(first.home,"pet.json")),"restore lost preferences");
            using (var manager = new InstanceManager()) {
                manager.CreateControl();
                Assert(manager.Controls.Count>=5,"manager controls missing");
                using(var image=new Bitmap(manager.Width,manager.Height)){
                    manager.DrawToBitmap(image,new Rectangle(Point.Empty,manager.Size));
                    if (args.Length == 1 && args[0]=="capture") image.Save(Path.Combine(Agent.Root,"snapshot.png"));
                }
            }
            Console.WriteLine("isolated launcher passed");
        }
    }
}

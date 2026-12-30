import { access, constants, readFile } from 'node:fs/promises'
import { binary } from '../src/profile.mjs'

const metadata = JSON.parse(await readFile('runtime/platform.json', 'utf8').catch(() => {
  throw new Error('Missing runtime. Run npm run build before packing.')
}))
if (metadata.platform !== process.platform || metadata.arch !== process.arch) throw new Error('Rebuild on the target platform.')
await access(binary, constants.X_OK)
await access('runtime/opencot-remote'+(process.platform==='win32'?'.exe':''),constants.X_OK)
await access('runtime/opencot-remote-LICENSES.txt')
for (const file of ['install.mjs','agent-profile.ts','agent-connection.ts']) await access('desktop/' + file)
await access('src/workspace.mjs')
await access('src/reader-contract.mjs')
await access('portable/desktop-mac.m')
await access('portable/desktop-x11.py')
await access('portable/desktop-atspi.py')
await access('portable/desktop-lease.py')
if(process.platform==='darwin'&&process.arch==='arm64')await access('runtime/opencot-desktop-mac',constants.X_OK)
for (const file of ['Dockerfile','Dockerfile.dockerignore','compose.yaml','start.sh','opencot-agent.service']) await access('deploy/'+file)
await access('src/web/models.js')
for (const file of ['agent-capabilities.mjs','web/capabilities.js','work.mjs','work-commands.mjs','work-files.mjs','web/work.js','chat-question.mjs','transcript.mjs','owner-desk.mjs','owner-reply.mjs','web/owner.js','web/transcript.js','web/inbox.js','web/channel-center.js','web/folders.js','folders.mjs','channel-center.mjs','channel-events.mjs','channel-history.mjs','web/inbox.css','setup.mjs','channel-setup.mjs','web/setup.js','conversation-index.mjs','conversation-sources.mjs']) await access('src/'+file)
await access('kernel/native/opencot-host-core/src/runtime/work.rs')
for (const asset of ['instances.mjs','instance-lease.mjs','pet-activity.mjs','pet-bridge.mjs','pet-themes.mjs','web/tool-skills.js','skill-tools.mjs','skill-fixture.mjs','plugin-clients.mjs','plugin-clients-builtin.mjs','runtime-routing.mjs','web/engines.js','engines.mjs','engine-runner.mjs','evaluation.mjs','skill-processes.mjs','web/flows.js','workflow-proof.mjs','workflow-spec.mjs','workflows.mjs','projects-memory.mjs','goal-acceptance.mjs','web/projects.js','projects.mjs','web/roles.js','native-desktop.mjs','execution.mjs','mcp.mjs','channel-adapter.mjs','live-chat.mjs','web/market.js','web/workbench.js','attachments.mjs','web/chat-tools.js','skill-learning.mjs','plugin-bundle.mjs','plugin-market.mjs','plugin-examples.mjs','plugin-source.mjs']) await access('src/'+asset)
for (const asset of ['dispatch.mjs','channel-queue.mjs','memory-pages.mjs','memory-topics.mjs','supervision.mjs','web/dispatch.js','library.mjs','web/library.js','fleet.mjs','fleet-files.mjs','fleet-skills.mjs','fleet-worker.mjs','web/fleet.js','computer.mjs','computer-runtime.mjs','computer-bridge.mjs','computer-actions.mjs','web/computer.js','goal-tools.mjs','goal-notices.mjs','goal-follow.mjs','studio-control.mjs','skill-evolution.mjs','goal-coordination.mjs','studio-focus.mjs','goal-files.mjs','goals.mjs','studio-runs.mjs','studio.mjs','skill.mjs','reflection.mjs','connections.mjs','wechat.mjs','qr.mjs','web/extensions.js','plugins.mjs','plugin-store.mjs','plugin-index.mjs','continuity.mjs']) await access('src/'+asset)
for (const file of ['pet.js','pet.html','pet.css','reader.js','reader.css','vendor-marked.js','vendor-highlight.js'])await access('src/web/'+file)
for (const file of ['models.mjs','cloud.mjs','chat-models.mjs']) await access('src/' + file)
for (const asset of ['web.mjs', 'web-access.mjs', 'web-remote.mjs', 'web/index.html', 'web/app.js', 'web/theme.css']) await access('src/' + asset)
if (JSON.parse(await readFile('package.json', 'utf8')).opencotRuntime !== 1) throw new Error('Missing runtime marker.')
for (const name of ['maintenance', 'backup', 'release', 'health', 'operations']) await access('src/' + name + '.mjs')
if (metadata.platform === 'win32') {
  await access('runtime/opencot-desktop.exe', constants.X_OK)
  await access('windows/NativeDesktop.cs')
  await access('scripts/build-desktop.mjs')
  await access('runtime/opencot-service.exe', constants.X_OK)
  for (const file of ['InstanceLauncher.cs','InstanceManager.cs','PetController.cs','PetChat.cs','PetSetup.cs','PetAttachments.cs','PetReader.cs','PetConversation.cs','PetBridge.cs','PetArt.cs','Ants.png','pet.mjs','Host.cs','Manager.cs','Tray.cs','Artwork.cs','Installer.nsi','shell.mjs','Computer.ps1']) await access('windows/' + file)
  await access('scripts/build-installer.mjs')
}
for (const path of ['LICENSE', 'LICENSE-GPL-3.0', 'NOTICE', 'native/opencot-llm-rs/NOTICE',
  'native/Cargo.lock', 'native/opencot-host-core/src/main.rs', 'native/opencot-host-core/src/runtime/stdio.rs',
  'native/opencot-host-core/src/runtime/telegram.rs', 'native/opencot-host-core/src/runtime/scheduled.rs',
  'native/opencot-agent-core/src/runtime',
  'README.md', 'THIRD-PARTY-RUST.html']) {
  await access('kernel/' + path)
}

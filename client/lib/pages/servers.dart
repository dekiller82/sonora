import 'dart:io';

import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../state.dart';
import '../theme.dart';
import '../widgets/common.dart';
import '../widgets/together.dart';
import 'sign_in.dart';
import 'sound.dart';
import 'stats.dart';
import 'updates.dart';

class ServersPage extends StatefulWidget {
  const ServersPage({super.key});
  @override
  State<ServersPage> createState() => _ServersPageState();
}

class _ServersPageState extends State<ServersPage> {
  late final _devices = core.soundDevices();
  String? _output = core.soundDevice();
  bool _autoplay = core.autoplay();

  @override
  Widget build(BuildContext context) => Material(
    color: C.panel,
    child: SafeArea(
      bottom: false,
      child: ListenableBuilder(
        listenable: store,
        builder: (context, _) => ListView(
          padding: const EdgeInsets.fromLTRB(8, 8, 8, 32),
          children: [
            const Row(children: [BackButton(), Text('Settings', style: TextStyle(fontSize: 24, fontWeight: FontWeight.w700))]),
            const _Heading('Servers'),
            for (final s in store.servers)
              ListTile(
                leading: Icon(s.problem.isEmpty ? Icons.cloud_done_rounded : Icons.cloud_off_rounded, color: s.problem.isEmpty ? C.accent : C.dim),
                title: Text(s.name),
                subtitle: Text('${s.problem.isEmpty ? count(s.tracks, 'track') : s.problem} • ${s.username}\n${s.elsewhere ? 'Connected from elsewhere' : s.address}', maxLines: 3, overflow: TextOverflow.ellipsis, style: const TextStyle(color: C.dim)),
                isThreeLine: true,
                trailing: PopupMenuButton<void Function()>(
                  tooltip: 'Options for ${s.name}',
                  onSelected: (run) => run(),
                  itemBuilder: (_) => [
                    if (s.problem.isEmpty) ...[
                      PopupMenuItem(value: () => showInvitation(context, s), child: const Text('Sign in another device')),
                      PopupMenuItem(value: () => showDevices(context, s), child: const Text('Signed-in devices')),
                      if (s.awayOffered) PopupMenuItem(value: () => showRecoveryCode(context, s), child: const Text('Recovery code')),
                    ],
                    PopupMenuItem(value: () => _remove(s), child: const Text('Remove this server')),
                  ],
                ),
              ),
            if (core.away() != null || store.servers.any((s) => s.awayOffered))
              SwitchListTile(
                secondary: const Icon(Icons.public_rounded),
                title: const Text('Connect away from home'),
                subtitle: const Text('Finds your server through BitTorrent’s public network, which can see this device’s internet address. Used only when the server is not on this network.', style: TextStyle(color: C.dim)),
                value: core.away() ?? false,
                onChanged: (v) async {
                  await attempt(() => core.setAway(on_: v));
                  if (mounted) setState(() {});
                },
              ),
            if (Platform.isAndroid) ListTile(leading: const Icon(Icons.qr_code_scanner_rounded), title: const Text('Scan a QR code'), subtitle: const Text('Lets in a new device, or signs you in to another server.', style: TextStyle(color: C.dim)), onTap: scanAndOpen),
            ListTile(leading: const Icon(Icons.add_rounded), title: const Text('Add a server'), onTap: () => showDialog<void>(context: context, useRootNavigator: true, builder: (c) => Dialog(child: Padding(padding: const EdgeInsets.all(24), child: SignInForm(onDone: () => Navigator.pop(c)))))),
            const InvitationSettings(),
            const _Heading('Playback'),
            FutureBuilder(
              future: _devices,
              builder: (_, d) => ListTile(
                leading: const Icon(Icons.speaker_rounded),
                title: const Text('Sound device'),
                trailing: DropdownButton<String?>(
                  value: (d.data ?? []).contains(_output) ? _output : null,
                  underline: const SizedBox.shrink(),
                  items: [
                    const DropdownMenuItem(child: Text('System default')),
                    for (final n in {...?d.data}) DropdownMenuItem(value: n, child: ConstrainedBox(constraints: const BoxConstraints(maxWidth: 200), child: Text(n, overflow: TextOverflow.ellipsis))),
                  ],
                  onChanged: (v) {
                    setState(() => _output = v);
                    attempt(() => core.setSoundDevice(name: v));
                  },
                ),
              ),
            ),
            SwitchListTile(
              secondary: const Icon(Icons.all_inclusive_rounded),
              title: const Text('Autoplay'),
              subtitle: const Text('Similar songs keep playing after your queue ends.', style: TextStyle(color: C.dim)),
              value: _autoplay,
              onChanged: (v) {
                setState(() => _autoplay = v);
                attempt(() => core.setAutoplay(on_: v));
              },
            ),
            const QualitySettings(),
            const SoundSettings(),
            const _Heading('You'),
            ListTile(leading: const Icon(Icons.insights_rounded), title: const Text('Listening stats'), onTap: () => openPage(const StatsPage())),
            ListenableBuilder(listenable: appUpdate, builder: (_, _) => ListTile(leading: const Icon(Icons.system_update_alt_rounded), title: const Text('Updates'), subtitle: Text(appUpdate.value == null ? 'Sonora ${core.appVersion()}' : 'Sonora ${appUpdate.value!.version} is available', style: TextStyle(color: appUpdate.value == null ? C.dim : C.accent)), onTap: () => openPage(const UpdatesPage()))),
            ListTile(leading: const Icon(Icons.info_outline_rounded), title: const Text('Licences'), onTap: () => showLicensePage(context: context, applicationName: 'Sonora', useRootNavigator: true)),
          ],
        ),
      ),
    ),
  );

  Future<void> _remove(core.ServerView s) async {
    final yes = await showDialog<bool>(
      context: context,
      useRootNavigator: true,
      builder: (c) => AlertDialog(
        title: Text('Remove ${s.name}?'),
        content: const Text('Its songs and downloads leave this device. Nothing changes on the server.'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(c, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(c, true), child: const Text('Remove')),
        ],
      ),
    );
    if (yes == true) await attempt(() => core.removeServer(id: s.id));
  }
}

class _Heading extends StatelessWidget {
  const _Heading(this.text);
  final String text;
  @override
  Widget build(BuildContext context) => Padding(padding: const EdgeInsets.fromLTRB(16, 24, 16, 4), child: Text(text, style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w700)));
}

class WelcomePage extends StatelessWidget {
  const WelcomePage({super.key});
  @override
  Widget build(BuildContext context) => const Scaffold(
    backgroundColor: C.panel,
    body: SafeArea(
      child: Center(
        child: SingleChildScrollView(
          padding: EdgeInsets.all(24),
          child: Column(children: [Icon(Icons.graphic_eq_rounded, size: 72, color: C.accent), Text('Sonora', style: TextStyle(fontSize: 48, fontWeight: FontWeight.w800, letterSpacing: -1.5)), SizedBox(height: 32), SignInForm()]),
        ),
      ),
    ),
  );
}

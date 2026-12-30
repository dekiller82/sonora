import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../state.dart';
import '../theme.dart';
import '../widgets/common.dart';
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
                subtitle: Text('${s.problem.isEmpty ? count(s.tracks, 'track') : s.problem} • ${s.username}\n${s.address}', maxLines: 3, overflow: TextOverflow.ellipsis, style: const TextStyle(color: C.dim)),
                isThreeLine: true,
                trailing: IconButton(tooltip: 'Remove ${s.name}', onPressed: () => _remove(s), icon: const Icon(Icons.logout_rounded)),
              ),
            ListTile(leading: const Icon(Icons.add_rounded), title: const Text('Add a server'), onTap: () => showDialog<void>(context: context, useRootNavigator: true, builder: (c) => Dialog(child: Padding(padding: const EdgeInsets.all(24), child: SignInForm(onDone: () => Navigator.pop(c)))))),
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

/// Connects to a server. A new server gets its first account here too.
class SignInForm extends StatefulWidget {
  const SignInForm({super.key, this.onDone});
  final VoidCallback? onDone;
  @override
  State<SignInForm> createState() => _SignInFormState();
}

class _SignInFormState extends State<SignInForm> {
  final _address = TextEditingController(), _user = TextEditingController(), _password = TextEditingController();
  core.ServerInfo? _info;
  String? _error;
  bool _busy = false;

  @override
  void dispose() {
    for (final c in [_address, _user, _password]) {
      c.dispose();
    }
    super.dispose();
  }

  Future<void> _go() async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      if (_info == null) {
        final i = await core.serverInfo(address: _address.text);
        if (mounted) setState(() => _info = i);
      } else {
        await core.addServer(address: _address.text, username: _user.text, password: _password.text);
        widget.onDone?.call();
      }
    } catch (e) {
      if (mounted) setState(() => _error = errorText(e));
    }
    if (mounted) setState(() => _busy = false);
  }

  @override
  Widget build(BuildContext context) {
    final i = _info;
    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 400),
      child: AutofillGroup(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          spacing: 16,
          children: [
            Text(i == null ? 'Connect to a server' : (i.setupRequired ? 'Set up your new server' : 'Sign in to ${i.name}'), style: const TextStyle(fontSize: 24, fontWeight: FontWeight.w700)),
            if (i == null) ...[
              const Text('Enter the address of your Sonora server, or its code if you are away from home.', style: TextStyle(color: C.dim)),
              TextField(controller: _address, autofocus: true, autocorrect: false, keyboardType: TextInputType.url, decoration: const InputDecoration(labelText: 'Address or code', hintText: '192.168.1.10'), onSubmitted: (_) => _go()),
            ] else ...[
              if (i.setupRequired) const Text('This makes the administrator account.', style: TextStyle(color: C.dim)),
              TextField(controller: _user, autofocus: true, autocorrect: false, autofillHints: const [AutofillHints.username], textInputAction: TextInputAction.next, decoration: const InputDecoration(labelText: 'User name')),
              TextField(controller: _password, obscureText: true, autofillHints: const [AutofillHints.password], decoration: InputDecoration(labelText: i.setupRequired ? 'Password (at least 8 characters)' : 'Password'), onSubmitted: (_) => _go()),
            ],
            if (_error != null) Semantics(liveRegion: true, child: Text(_error!, style: const TextStyle(color: C.error))),
            FilledButton(onPressed: _busy ? null : _go, child: _busy ? const SizedBox.square(dimension: 20, child: CircularProgressIndicator(strokeWidth: 2)) : Text(i == null ? 'Continue' : (i.setupRequired ? 'Create account' : 'Sign in'))),
            if (i != null) TextButton(onPressed: () => setState(() => _info = null), child: const Text('Use another address')),
          ],
        ),
      ),
    );
  }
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

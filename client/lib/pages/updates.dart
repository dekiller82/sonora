import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:path_provider/path_provider.dart';

import '../src/rust/api/app.dart' as core;
import '../state.dart';
import '../theme.dart';
import '../widgets/common.dart';

const _android = MethodChannel('sonora/updates');

/// The newer version of the app, when there is one.
final appUpdate = ValueNotifier<core.UpdateView?>(null);

/// Looks for a new app version at start and then once a day.
Future<void> watchForUpdates() async {
  if (!Platform.isAndroid) {
    final problem = await core.cleanUpUpdate();
    if (problem != null) say('Sonora could not be updated: $problem');
  }
  if (!core.updatesConfigured()) return;
  while (true) {
    // Not on the first screen of a new app, where the person is still signing in.
    if (core.updateChecks() == null && store.servers.isNotEmpty) await inTurn(_askToCheck);
    if (core.updateChecks() != true) {
      await Future<void>.delayed(const Duration(minutes: 1));
      continue;
    }
    final before = appUpdate.value?.version;
    try {
      appUpdate.value = await core.checkUpdate();
    } catch (_) {} // offline is normal here, and the page shows problems when a person asks
    final v = appUpdate.value?.version;
    if (v != null && v != before) {
      messenger.currentState?.showSnackBar(SnackBar(content: Text('Sonora $v is available'), persist: false, duration: const Duration(seconds: 8), action: SnackBarAction(label: 'See update', onPressed: () => openPage(const UpdatesPage()))));
    }
    await Future<void>.delayed(const Duration(days: 1));
  }
}

Future<void> _askToCheck() async {
  final context = rootNavigator.currentContext;
  if (context == null) return;
  final yes = await showDialog<bool>(
    context: context,
    builder: (c) => AlertDialog(
      title: const Text('Look for new versions?'),
      content: const Text('Sonora can ask GitHub once a day whether there is a new version. It sends nothing about you or your music. You can change this in Settings, under Updates.'),
      actions: [TextButton(onPressed: () => Navigator.pop(c, false), child: const Text('No')), FilledButton(onPressed: () => Navigator.pop(c, true), child: const Text('Yes'))],
    ),
  );
  if (yes != null) await attempt(() => core.setUpdateChecks(on_: yes));
}

String megabytes(num bytes) => '${(bytes / 1e6).toStringAsFixed(bytes < 1e7 ? 1 : 0)} MB';

class UpdatesPage extends StatefulWidget {
  const UpdatesPage({super.key});
  @override
  State<UpdatesPage> createState() => _UpdatesPageState();
}

class _UpdatesPageState extends State<UpdatesPage> {
  bool _checking = false, _installing = false, _checked = false;
  String? _error;
  Timer? _timer;

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  Future<void> _run(Future<void> Function() work) async {
    setState(() => _error = null);
    try {
      await work();
    } catch (e) {
      if (mounted) setState(() => _error = e is PlatformException ? e.message : errorText(e));
    }
  }

  Future<void> _check() async {
    _checking = true;
    await _run(() async {
      appUpdate.value = await core.checkUpdate();
      _checked = true;
    });
    if (mounted) setState(() => _checking = false);
  }

  Future<void> _install() async {
    _installing = true;
    _timer = Timer.periodic(const Duration(milliseconds: 200), (_) => setState(() {}));
    await _run(() async {
      final package = await core.installUpdate(cache: (await getTemporaryDirectory()).path);
      if (package == null) {
        await core.restartApp();
      } else {
        // Android asks before it installs, and closes the app when it does.
        await _android.invokeMethod<void>('install', package);
      }
    });
    _timer?.cancel();
    if (mounted) setState(() => _installing = false);
  }

  @override
  Widget build(BuildContext context) => Material(
    color: C.panel,
    child: SafeArea(
      bottom: false,
      child: ListenableBuilder(
        listenable: Listenable.merge([store, appUpdate]),
        builder: (context, _) {
          final u = appUpdate.value, ready = core.updatesConfigured(), got = core.updateReceived();
          final size = u?.size ?? 0;
          return ListView(
            padding: const EdgeInsets.fromLTRB(8, 8, 8, 32),
            children: [
              const Row(children: [BackButton(), Text('Updates', style: TextStyle(fontSize: 24, fontWeight: FontWeight.w700))]),
              UpdateTile(
                name: 'This app',
                version: core.appVersion(),
                status: !ready
                    ? 'This build has no update service yet'
                    : _installing
                    ? (got < size ? 'Downloading ${megabytes(got)} of ${megabytes(size)}' : 'Installing')
                    : _checked && u == null
                    ? 'This is the newest version'
                    : null,
                available: u?.version,
                notes: u?.notes ?? '',
                size: size,
                error: _error,
                progress: _installing ? (size > 0 && got < size ? got / size : -1) : null,
                busy: _checking || _installing,
                onCheck: ready ? _check : null,
                onInstall: _install,
              ),
              if (ready)
                SwitchListTile(
                  title: const Text('Look for new versions of this app'),
                  subtitle: const Text('Asks GitHub once a day.', style: TextStyle(color: C.dim)),
                  value: core.updateChecks() ?? false,
                  onChanged: (v) async {
                    await attempt(() => core.setUpdateChecks(on_: v));
                    if (mounted) setState(() {});
                  },
                ),
              for (final s in store.servers) _ServerUpdate(s, key: ValueKey(s.id)),
            ],
          );
        },
      ),
    ),
  );
}

/// Updates for a server. Shows nothing to people who are not its administrator.
class _ServerUpdate extends StatefulWidget {
  const _ServerUpdate(this.server, {super.key});
  final core.ServerView server;
  @override
  State<_ServerUpdate> createState() => _ServerUpdateState();
}

class _ServerUpdateState extends State<_ServerUpdate> {
  Map<String, dynamic>? _u;
  String? _error, _from;
  bool _busy = false;
  Timer? _timer;

  @override
  void initState() {
    super.initState();
    _ask('');
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  Future<void> _ask(String action) async {
    if (action.isNotEmpty) setState(() => _busy = true);
    try {
      final text = await core.serverUpdate(id: widget.server.id, action: action);
      if (!mounted) return;
      if (text.isNotEmpty) _u = jsonDecode(text) as Map<String, dynamic>;
      _error = _u?['error'] as String?;
      if (action == 'install') {
        _from = _u?['version'] as String?;
        _timer = Timer.periodic(const Duration(seconds: 1), (_) => _ask(''));
      } else if (_from != null && _u!['installing'] == false) {
        // It is back, as the new version or with the reason it stayed on the old one.
        _timer?.cancel();
        if (_u!['version'] != _from) say('${widget.server.name} now runs Sonora ${_u!['version']}');
        _from = null;
      }
    } catch (e) {
      // While it restarts, a server does not answer for a few seconds.
      if (_from == null && action.isNotEmpty) _error = errorText(e);
    }
    if (mounted) setState(() => _busy = false);
  }

  @override
  Widget build(BuildContext context) {
    final u = _u;
    if (u == null) return const SizedBox.shrink();
    final a = u['available'] as Map<String, dynamic>?, size = (a?['size'] as int?) ?? 0, got = u['received'] as int;
    final failed = a != null && u['failed'] == a['version'];
    return UpdateTile(
      name: widget.server.name,
      version: u['version'] as String,
      status: u['configured'] == false
          ? 'This build has no update service yet'
          : _from != null
          ? (got < size ? 'Downloading ${megabytes(got)} of ${megabytes(size)}' : 'Installing and restarting')
          : a == null && u['checkedAt'] != 0 && _error == null
          ? 'This is the newest version'
          : null,
      available: a?['version'] as String?,
      notes: a?['notes'] as String? ?? '',
      size: size,
      error: _error ?? (failed ? 'Sonora ${a['version']} could not start on this server, so the last version was put back.' : null),
      progress: _from == null ? null : (got < size ? got / size : -1),
      busy: _busy || _from != null,
      onCheck: u['configured'] == true ? () => _ask('check') : null,
      onInstall: () => _ask('install'),
    );
  }
}

class UpdateTile extends StatelessWidget {
  const UpdateTile({super.key, required this.name, required this.version, this.status, this.available, required this.notes, required this.size, this.error, this.progress, required this.busy, this.onCheck, required this.onInstall});
  final String name, version, notes;
  final String? status, available, error;
  final int size;

  /// Below zero while working for an unknown time.
  final double? progress;
  final bool busy;
  final VoidCallback? onCheck;
  final VoidCallback onInstall;

  @override
  Widget build(BuildContext context) => Container(
    margin: const EdgeInsets.fromLTRB(8, 12, 8, 0),
    padding: const EdgeInsets.all(16),
    decoration: BoxDecoration(color: C.raised, borderRadius: BorderRadius.circular(8)),
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      spacing: 8,
      children: [
        Text(name, style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w700)),
        Text('Version $version${status == null ? '' : '. $status'}', style: const TextStyle(color: C.dim)),
        if (available != null) ...[
          Text('Sonora $available is available (${megabytes(size)})'),
          if (notes.isNotEmpty) Text(notes, style: const TextStyle(color: C.dim)),
        ],
        if (error != null) Semantics(liveRegion: true, child: Text(error!, style: const TextStyle(color: C.error))),
        if (progress != null) LinearProgressIndicator(value: progress! < 0 ? null : progress),
        if (onCheck != null)
          Row(
            spacing: 8,
            children: [
              if (available != null) FilledButton(onPressed: busy ? null : onInstall, child: const Text('Update and restart')),
              TextButton(onPressed: busy ? null : onCheck, child: const Text('Check now')),
            ],
          ),
      ],
    ),
  );
}

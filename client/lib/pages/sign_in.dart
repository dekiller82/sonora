import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../state.dart';
import '../theme.dart';
import '../widgets/common.dart';

const _links = MethodChannel('sonora/links');

/// Reads a QR code with the camera. Null when the person went back.
Future<String?> scanCode() => _links.invokeMethod<String>('scan');

/// Opens sign-in links that another app passes on, such as the phone's camera.
Future<void> watchLinks() async {
  if (!Platform.isAndroid) return;
  _links.setMethodCallHandler((call) async {
    if (call.method == 'link') await openLink(call.arguments as String);
  });
  final first = await _links.invokeMethod<String>('first');
  if (first != null) await openLink(first);
}

/// Handles a scanned or pasted code, after the person agreed. Returns true when it signed in or approved a device.
Future<bool> openLink(String link) async {
  final address = core.linkAddress(link: link);
  if (address != null) {
    final away = core.linkAway(link: link) && core.away() == null ? '\n\nAway from home, this device finds the server through BitTorrent’s public network, where other computers can see its internet address. You can turn that off in Settings.' : '';
    final yes = await _ask('Sign in to this server?', 'The code leads to the server at $address. Only go on if you or someone you trust made it.$away', 'Sign in');
    return yes && await _join(link);
  }
  final core.DeviceRequest r;
  try {
    r = core.readRequest(link: link);
  } catch (e) {
    say(errorText(e));
    return false;
  }
  final yes = await _ask('Let in “${r.device}”?', 'It will be signed in to ${r.server} as you. Only approve a device that is in front of you, never a code that someone sent you.', 'Approve');
  return yes && await attempt(() => core.approveDevice(link: link), done: '${r.device} is approved');
}

/// Signs in, and shows each step. From elsewhere it can take a minute.
Future<bool> _join(String link) async {
  final context = rootNavigator.currentContext;
  if (context == null) return false;
  final work = core.joinServer(link: link);
  final error = await showDialog<String>(context: context, barrierDismissible: false, builder: (_) => _Joining(work));
  if (error == null) return false;
  if (error.isEmpty) {
    say('You are signed in');
    return true;
  }
  await showDialog<void>(
    context: rootNavigator.currentContext!,
    builder: (c) => AlertDialog(title: const Text('Could not connect'), content: SelectableText(error), actions: [FilledButton(onPressed: () => Navigator.pop(c), child: const Text('Close'))]),
  );
  return false;
}

class _Joining extends StatefulWidget {
  const _Joining(this.work);
  final Future<void> work;
  @override
  State<_Joining> createState() => _JoiningState();
}

class _JoiningState extends State<_Joining> {
  late final Timer _timer;

  @override
  void initState() {
    super.initState();
    _timer = Timer.periodic(const Duration(milliseconds: 300), (_) => setState(() {}));
    widget.work.then((_) => _close(''), onError: (Object e) => _close(errorText(e)));
  }

  void _close(String error) {
    if (mounted) Navigator.pop(context, error);
  }

  @override
  void dispose() {
    _timer.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final now = core.joinProgress();
    return PopScope(
      canPop: false,
      child: AlertDialog(
        title: const Text('Connecting to the server'),
        content: Row(
          spacing: 16,
          children: [
            const SizedBox.square(dimension: 24, child: CircularProgressIndicator(strokeWidth: 3)),
            Expanded(
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [Semantics(liveRegion: true, child: Text(now.isEmpty ? 'Looking on this network' : now)), const Text('From another network this can take a minute.', style: TextStyle(color: C.dim))],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

Future<bool> _ask(String title, String text, String yes) async {
  final context = rootNavigator.currentContext;
  if (context == null) return false;
  return await showDialog<bool>(
        context: context,
        builder: (c) => AlertDialog(
          title: Text(title),
          content: Text(text),
          actions: [TextButton(onPressed: () => Navigator.pop(c, false), child: const Text('Cancel')), FilledButton(onPressed: () => Navigator.pop(c, true), child: Text(yes))],
        ),
      ) ??
      false;
}

Future<bool> scanAndOpen() async {
  String? code;
  if (!await attempt(() async => code = await scanCode()) || code == null) return false;
  return openLink(code!);
}

class QrCode extends StatelessWidget {
  const QrCode(this.rows, {super.key});
  final List<String> rows;
  @override
  Widget build(BuildContext context) => Center(
    child: Semantics(
      label: 'QR code',
      image: true,
      child: Container(
        width: 232,
        height: 232,
        padding: const EdgeInsets.all(20),
        decoration: BoxDecoration(color: Colors.white, borderRadius: BorderRadius.circular(8)),
        child: CustomPaint(painter: _QrPainter(rows)),
      ),
    ),
  );
}

class _QrPainter extends CustomPainter {
  _QrPainter(this.rows);
  final List<String> rows;
  @override
  void paint(Canvas canvas, Size size) {
    final s = size.width / rows.length, p = Paint()..color = Colors.black..isAntiAlias = false;
    for (final (y, row) in rows.indexed) {
      for (var x = 0; x < row.length; x++) {
        if (row[x] == '1') canvas.drawRect(Rect.fromLTWH(x * s, y * s, s, s), p);
      }
    }
  }

  @override
  bool shouldRepaint(_QrPainter old) => old.rows != rows;
}

/// Asks once whether this device may look for its servers from elsewhere, as soon as one of them offers that.
void watchAwayQuestion() {
  var asking = false;
  Future<void> look() async {
    if (asking || core.away() != null || !store.servers.any((s) => s.awayOffered)) return;
    asking = true;
    await inTurn(_askAway);
    asking = false;
  }

  store.addListener(look);
  unawaited(look());
}

Future<void> _askAway() async {
  final context = rootNavigator.currentContext;
  if (context == null) return;
  final yes = await showDialog<bool>(
    context: context,
    barrierDismissible: false,
    builder: (c) => AlertDialog(
      title: const Text('Listen away from home?'),
      content: const Text(
        'This device can connect straight to your server from anywhere. It finds the server through BitTorrent’s public network, where other computers can see this device’s internet address. '
        'Your music and sign-in stay encrypted between this device and your server.\n\nYou can change this in Settings, under Servers.',
      ),
      actions: [TextButton(onPressed: () => Navigator.pop(c, false), child: const Text('Only at home')), FilledButton(onPressed: () => Navigator.pop(c, true), child: const Text('Allow'))],
    ),
  );
  if (yes != null) await attempt(() => core.setAway(on_: yes));
}

/// Shows a code to keep, for when no signed-in device is near.
Future<void> showRecoveryCode(BuildContext context, core.ServerView server) async {
  final yes = await _ask('Make a recovery code?', 'It signs you in to ${server.name} when you have no other device with you, also away from home. It replaces your last recovery code.', 'Make code');
  core.Invitation? i;
  if (!yes || !await attempt(() async => i = await core.recoveryCode(id: server.id)) || !context.mounted) return;
  await _showCode(context, 'Your recovery code', 'Print this code or keep the link in a password manager. It works once and does not run out. Anyone who has it can sign in as you. Making a new one, changing your password or signing out this device ends it.', i!);
}

/// Shows a code that signs in another device as the same person.
Future<void> showInvitation(BuildContext context, core.ServerView server) async {
  core.Invitation? i;
  if (!await attempt(() async => i = await core.invite(id: server.id)) || !context.mounted) return;
  await _showCode(context, 'Sign in another device', 'In Sonora on the other device, scan this code or paste the link where it asks for an address. It works once, within five minutes. Anyone who has it can sign in as you, so do not share it.', i!);
}

Future<void> _showCode(BuildContext context, String title, String text, core.Invitation i) => showDialog<void>(
    context: context,
    useRootNavigator: true,
    builder: (c) => AlertDialog(
      title: Text(title),
      content: SizedBox(
        width: 360,
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            spacing: 16,
            children: [
              Text(text, style: const TextStyle(color: C.dim)),
              QrCode(i.rows),
            ],
          ),
        ),
      ),
      actions: [
        TextButton(
          onPressed: () async {
            await Clipboard.setData(ClipboardData(text: i.link));
            say('Link copied');
          },
          child: const Text('Copy link'),
        ),
        FilledButton(onPressed: () => Navigator.pop(c), child: const Text('Done')),
      ],
    ),
  );

/// The devices that are signed in on a server.
Future<void> showDevices(BuildContext context, core.ServerView server) => showDialog<void>(context: context, useRootNavigator: true, builder: (_) => _Devices(server));

class _Devices extends StatefulWidget {
  const _Devices(this.server);
  final core.ServerView server;
  @override
  State<_Devices> createState() => _DevicesState();
}

class _DevicesState extends State<_Devices> {
  List<Map<String, dynamic>>? _all;
  String? _error;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    try {
      final all = jsonDecode(await core.signedInDevices(id: widget.server.id)) as List;
      if (mounted) setState(() => _all = all.cast());
    } catch (e) {
      if (mounted) setState(() => _error = errorText(e));
    }
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: Text('Devices on ${widget.server.name}'),
    content: SizedBox(
      width: 420,
      child: _error != null
          ? Text(_error!, style: const TextStyle(color: C.error))
          : _all == null
          ? const Center(heightFactor: 2, child: CircularProgressIndicator())
          : ListView(
              shrinkWrap: true,
              children: [
                for (final d in _all!)
                  ListTile(
                    contentPadding: EdgeInsets.zero,
                    title: Text((d['name'] as String).isEmpty ? 'Unnamed device' : d['name'] as String),
                    subtitle: Text(d['this'] == true ? 'This device' : 'Last used ${_day(d['seen'] as int)}', style: const TextStyle(color: C.dim)),
                    trailing: d['this'] == true
                        ? null
                        : TextButton(
                            onPressed: () async {
                              await attempt(() => core.removeDevice(id: widget.server.id, device: d['id'] as String), done: 'Signed out');
                              await _load();
                            },
                            child: const Text('Sign out'),
                          ),
                  ),
              ],
            ),
    ),
    actions: [FilledButton(onPressed: () => Navigator.pop(context), child: const Text('Done'))],
  );

  String _day(int ms) {
    final d = DateTime.fromMillisecondsSinceEpoch(ms);
    return '${d.year}-${'${d.month}'.padLeft(2, '0')}-${'${d.day}'.padLeft(2, '0')}';
  }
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
  List<core.FoundServer> _found = [];
  core.ServerInfo? _info;
  core.Approval? _approval;
  String? _error;
  bool _busy = false, _usePassword = false;

  @override
  void initState() {
    super.initState();
    _search();
  }

  @override
  void dispose() {
    for (final c in [_address, _user, _password]) {
      c.dispose();
    }
    super.dispose();
  }

  Future<void> _search() async {
    while (mounted) {
      if (_info == null) {
        try {
          final all = await core.findServers();
          final known = {for (final s in store.servers) s.id};
          if (mounted) setState(() => _found = [for (final f in all) if (!known.contains(f.id)) f]);
        } catch (_) {} // typing the address still works
      }
      await Future<void>.delayed(const Duration(seconds: 3));
    }
  }

  Future<void> _run(Future<void> Function() work) async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await work();
    } catch (e) {
      if (mounted) setState(() => _error = errorText(e));
    }
    if (mounted) setState(() => _busy = false);
  }

  void _done() {
    if (mounted) widget.onDone?.call();
  }

  Future<void> _open() => _run(() async {
    final text = _address.text.trim();
    if (text.startsWith('sonora:')) {
      if (await openLink(text)) _done();
      return;
    }
    final i = await core.serverInfo(address: text);
    if (!mounted) return;
    setState(() {
      _info = i;
      _usePassword = i.setupRequired || i.pin.isEmpty;
    });
    if (!_usePassword) unawaited(_askApproval());
  });

  Future<void> _askApproval() async {
    final info = _info;
    try {
      final a = await core.askApproval(address: _address.text.trim());
      if (!mounted || _info != info) return;
      setState(() => _approval = a);
      await a.wait();
      if (mounted && _info == info) _done();
    } catch (e) {
      if (mounted && _info == info && !_usePassword) {
        setState(() {
          _error = errorText(e);
          _approval = null;
          _usePassword = true;
        });
      }
    }
  }

  Future<void> _signIn() => _run(() async {
    await core.addServer(address: _address.text, pin: _info!.pin, username: _user.text, password: _password.text);
    _done();
  });

  void _back() => setState(() {
    _info = null;
    _approval = null;
    _error = null;
  });

  Widget _button(String text, VoidCallback run) => FilledButton(onPressed: _busy ? null : run, child: _busy ? const SizedBox.square(dimension: 20, child: CircularProgressIndicator(strokeWidth: 2)) : Text(text));

  @override
  Widget build(BuildContext context) {
    final i = _info;
    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 400),
      child: SingleChildScrollView(
        child: AutofillGroup(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            spacing: 16,
            children: [
              Text(i == null ? 'Connect to a server' : (i.setupRequired ? 'Set up your new server' : 'Sign in to ${i.name}'), style: const TextStyle(fontSize: 24, fontWeight: FontWeight.w700)),
              if (i == null)
                ..._choose()
              else if (_usePassword)
                ..._account(i)
              else ...[
                const Text('Scan this code with Sonora on a phone where you are signed in: Settings, then Scan a QR code.', style: TextStyle(color: C.dim)),
                if (_approval == null) const SizedBox(height: 232, child: Center(child: CircularProgressIndicator())) else QrCode(_approval!.qr()),
                OutlinedButton(onPressed: () => setState(() => _usePassword = true), child: const Text('Use a password instead')),
              ],
              if (_error != null) Semantics(liveRegion: true, child: Text(_error!, style: const TextStyle(color: C.error))),
              if (i == null) _button('Continue', _open) else if (_usePassword) _button(i.setupRequired ? 'Create account' : 'Sign in', _signIn),
              if (i != null) TextButton(onPressed: _back, child: const Text('Use another server')),
            ],
          ),
        ),
      ),
    );
  }

  List<Widget> _choose() => [
    if (Platform.isAndroid)
      OutlinedButton.icon(
        onPressed: _busy ? null : () => _run(() async {
          if (await scanAndOpen()) _done();
        }),
        icon: const Icon(Icons.qr_code_scanner_rounded),
        label: const Text('Scan a QR code'),
      ),
    if (_found.isEmpty)
      const Text('Looking for servers on your home network', style: TextStyle(color: C.dim))
    else ...[
      const Text('On your home network', style: TextStyle(color: C.dim)),
      for (final f in _found)
        ListTile(
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8), side: const BorderSide(color: C.raised, width: 2)),
          leading: const Icon(Icons.dns_rounded),
          title: Text(f.name),
          subtitle: Text(f.address, style: const TextStyle(color: C.dim)),
          onTap: () {
            _address.text = f.address;
            _open();
          },
        ),
    ],
    TextField(
      controller: _address,
      autocorrect: false,
      keyboardType: TextInputType.url,
      decoration: const InputDecoration(labelText: 'Address or sign-in link', hintText: '192.168.1.10'),
      onSubmitted: (_) => _open(),
    ),
  ];

  List<Widget> _account(core.ServerInfo i) => [
    if (i.setupRequired) const Text('This makes the administrator account.', style: TextStyle(color: C.dim)),
    if (i.code.isNotEmpty)
      Container(
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(color: C.raised, borderRadius: BorderRadius.circular(8)),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          spacing: 4,
          children: [
            Text(i.code, style: const TextStyle(fontSize: 18, fontWeight: FontWeight.w700, letterSpacing: 1)),
            const Text('Check that the server shows the same security code, on its page or in its window. If it differs, stop: this is not your server.', style: TextStyle(color: C.dim)),
          ],
        ),
      ),
    TextField(controller: _user, autocorrect: false, autofillHints: const [AutofillHints.username], textInputAction: TextInputAction.next, decoration: const InputDecoration(labelText: 'User name')),
    TextField(controller: _password, obscureText: true, autofillHints: const [AutofillHints.password], decoration: InputDecoration(labelText: i.setupRequired ? 'Password (at least 8 characters)' : 'Password'), onSubmitted: (_) => _signIn()),
  ];
}

import 'package:material_ui/material_ui.dart';

import '../src/rust/api/together.dart' as core;
import '../state.dart';
import '../theme.dart';
import 'common.dart';

/// One line about the session or an invitation, or null when there is neither.
String? togetherLine() {
  final t = store.together;
  final asked = store.invitations.firstOrNull;
  if (t == null) return asked == null ? null : '${asked.from} invites you to listen together';
  if (!t.hosting) return t.held ? 'Listening with ${t.host}, paused here' : 'Listening with ${t.host}';
  final joined = t.people.where((p) => p.joined).toList();
  return switch (joined.length) { 0 => 'Listening together, nobody has joined yet', 1 => 'Listening with ${joined.first.name}', final n => 'Listening with $n people' };
}

/// Starts a session and invites the first person by name.
Future<void> listenTogether(BuildContext context) async {
  final servers = [for (final s in store.servers) if (store.togetherServers.contains(s.id)) s];
  if (servers.isEmpty) return;
  // The server of the song that plays comes first, because only its music is shared.
  final now = store.player.value?.song?.servers ?? const <String>[];
  servers.sort((a, b) => (now.contains(a.id) ? 0 : 1).compareTo(now.contains(b.id) ? 0 : 1));
  final server = servers.length == 1
      ? servers.first.id
      : await showDialog<String>(
          context: rootNavigator.currentContext!,
          builder: (c) => SimpleDialog(
            title: const Text('Listen together on'),
            children: [for (final s in servers) ListTile(leading: const Icon(Icons.dns_outlined), title: Text(s.name), onTap: () => Navigator.pop(c, s.id))],
          ),
        );
  if (server != null) await attempt(() => core.startTogether(server: server));
}

Future<void> _invite() async {
  final name = await askName('Invite someone', label: 'Their user name on this server', action: 'Invite');
  if (name != null) await attempt(() => core.invitePerson(name: name));
}

/// Invitations, the session, or a way to start one. Empty where no server offers it.
class TogetherSection extends StatelessWidget {
  const TogetherSection({super.key});

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([store, store.player]),
    builder: (context, _) {
      final t = store.together;
      const heading = TextStyle(fontWeight: FontWeight.w700), dim = TextStyle(color: C.dim);
      final elsewhere = (store.player.value?.device ?? '').isNotEmpty;
      final rows = <Widget>[
        for (final i in store.invitations) _Invitation(i, busy: t != null),
        if (t == null && store.togetherServers.isNotEmpty && !elsewhere)
          ListTile(
            leading: const Icon(Icons.group_add_outlined),
            title: const Text('Listen together'),
            subtitle: const Text('People on your server hear what you play, each on their own device.', style: dim),
            onTap: () => listenTogether(context),
          ),
        if (t != null && t.hosting) ...[
          const ListTile(
            leading: Icon(Icons.group_rounded, color: C.accent),
            title: Text('You are the host', style: heading),
            subtitle: Text('Your guests hear the music of this server that you play on this device.', style: dim),
          ),
          for (final p in t.people)
            ListTile(
              leading: const Icon(Icons.person_rounded),
              title: Text(p.name),
              subtitle: Text(p.joined ? 'Listening' : 'Invited', style: dim),
              trailing: IconButton(tooltip: p.joined ? 'Remove ${p.name}' : 'Take back the invitation', onPressed: () => attempt(() => core.removePerson(id: p.id)), icon: const Icon(Icons.close_rounded, size: 18)),
            ),
          ListTile(leading: const Icon(Icons.person_add_alt_1_rounded), title: const Text('Invite someone'), onTap: _invite),
          ListTile(leading: const Icon(Icons.stop_circle_outlined), title: const Text('Stop listening together'), onTap: () => attempt(core.stopTogether)),
        ],
        if (t != null && !t.hosting) ...[
          ListTile(
            leading: const Icon(Icons.group_rounded, color: C.accent),
            title: Text('Listening with ${t.host}', style: heading),
            subtitle: Text(
              [if (t.waiting.isEmpty) '${t.host} chooses the music.' else t.waiting, if (t.people.isNotEmpty) 'Also here: ${t.people.map((p) => p.name).join(', ')}'].join('\n'),
              style: dim,
            ),
          ),
          ListTile(leading: const Icon(Icons.logout_rounded), title: const Text('Leave'), subtitle: const Text('Your own queue comes back.', style: dim), onTap: () => attempt(core.stopTogether)),
        ],
      ];
      return rows.isEmpty ? const SizedBox.shrink() : Column(mainAxisSize: MainAxisSize.min, children: [...rows, const Divider(height: 16)]);
    },
  );
}

class _Invitation extends StatelessWidget {
  const _Invitation(this.i, {required this.busy});
  final core.InvitationView i;
  final bool busy;
  @override
  Widget build(BuildContext context) => Column(
    crossAxisAlignment: CrossAxisAlignment.start,
    children: [
      ListTile(
        leading: const Icon(Icons.group_rounded, color: C.accent),
        title: Text('${i.from} invites you to listen together', style: const TextStyle(fontWeight: FontWeight.w700)),
        subtitle: Text(busy ? 'Leave first to join.' : 'You hear what ${i.from} plays, on this device.', style: const TextStyle(color: C.dim)),
      ),
      Padding(
        padding: const EdgeInsets.fromLTRB(56, 0, 16, 8),
        child: Wrap(
          spacing: 8,
          runSpacing: 4,
          children: [
            FilledButton(onPressed: busy ? null : () => attempt(() => core.acceptInvitation(server: i.server, session: i.session)), child: const Text('Join')),
            TextButton(onPressed: () => attempt(() => core.declineInvitation(server: i.server, session: i.session)), child: const Text('Decline')),
          ],
        ),
      ),
    ],
  );
}

/// In the settings: who may send invitations. Empty where no server offers sessions.
class InvitationSettings extends StatelessWidget {
  const InvitationSettings({super.key});
  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: store,
    builder: (context, _) => Column(
      children: [
        for (final s in store.servers)
          if (store.welcome[s.id] case final on?)
            SwitchListTile(
              secondary: const Icon(Icons.group_outlined),
              title: const Text('Invitations to listen together'),
              subtitle: Text('People on ${s.name} who know your user name can invite you. Nothing plays until you accept.', style: const TextStyle(color: C.dim)),
              value: on,
              onChanged: (v) => attempt(() => core.welcomeInvitations(server: s.id, on_: v)),
            ),
      ],
    ),
  );
}

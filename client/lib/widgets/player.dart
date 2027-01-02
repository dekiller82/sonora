import 'dart:math' as math;
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart' hide RepeatMode;

import '../pages/artist.dart';
import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show PlayerView, RepeatMode, SongView;
import '../state.dart';
import '../theme.dart';
import 'artwork.dart';
import 'chapters.dart';
import 'common.dart';
import 'lyrics.dart';
import 'spoken.dart';
import 'tempo.dart';
import 'together.dart';
import 'waveform.dart';

void togglePlay() => core.setPlaying(on_: !(store.player.value?.playing ?? false));

class TransportButtons extends StatelessWidget {
  const TransportButtons(this.p, {super.key, this.large = false});
  final PlayerView p;
  final bool large;
  @override
  Widget build(BuildContext context) {
    if (p.song?.spoken ?? false) return SpokenButtons(p, large: large);
    final side = large ? 28.0 : 20.0, skip = large ? 40.0 : 24.0;
    final guest = store.guest, active = p.song != null && !guest;
    final parts = [
      IconButton(
        iconSize: side,
        tooltip: p.shuffle ? 'Shuffle is on' : 'Shuffle is off',
        onPressed: guest ? null : () => core.setShuffle(on_: !p.shuffle),
        icon: Icon(Icons.shuffle_rounded, color: p.shuffle ? C.accent : C.dim),
      ),
      IconButton(iconSize: skip, color: C.text, tooltip: 'Previous', onPressed: active ? core.previousSong : null, icon: const Icon(Icons.skip_previous_rounded)),
      PlayButton(size: large ? 64 : 36, color: C.text, iconColor: Colors.black, playing: p.playing, onTap: active || guest ? togglePlay : null),
      IconButton(iconSize: skip, color: C.text, tooltip: 'Next', onPressed: active ? core.nextSong : null, icon: const Icon(Icons.skip_next_rounded)),
      IconButton(
        iconSize: side,
        tooltip: switch (p.repeat) { RepeatMode.off => 'Repeat is off', RepeatMode.all => 'Repeats the queue', RepeatMode.one => 'Repeats this song' },
        onPressed: guest ? null : () => core.setRepeat(mode: switch (p.repeat) { RepeatMode.off => RepeatMode.all, RepeatMode.all => RepeatMode.one, RepeatMode.one => RepeatMode.off }),
        icon: Icon(p.repeat == RepeatMode.one ? Icons.repeat_one_rounded : Icons.repeat_rounded, color: p.repeat == RepeatMode.off ? C.dim : C.accent),
      ),
    ];
    return Row(mainAxisAlignment: large ? MainAxisAlignment.spaceBetween : MainAxisAlignment.center, spacing: large ? 0 : 8, children: parts);
  }
}

/// Says when sound is converted, because the file rate and the device rate differ.
String signalPath(PlayerView p) {
  final s = p.song;
  if (s == null) return '';
  if (p.remote || p.device.isNotEmpty) return s.codec.isEmpty ? '' : quality(s); // songs of other servers have no details
  final q = (p.small > 0 ? 'Opus ${p.small} kbps' : quality(s)) + (p.levelled ? ', volume levelled' : '');
  return p.outputRate > 0 && p.fileRate > 0 && p.outputRate != p.fileRate ? '$q, converted to ${(p.outputRate / 1000).toStringAsFixed(1)} kHz' : q;
}

/// Bottom bar on desktop.
class PlayerBar extends StatelessWidget {
  const PlayerBar({super.key, required this.panel, required this.onPanel});
  final SidePanelKind? panel;
  final void Function(SidePanelKind) onPanel;
  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: store.player,
    builder: (context, p, _) {
      if (p == null) return const SizedBox(height: Sizes.playerBar);
      final s = p.song;
      final width = MediaQuery.sizeOf(context).width;
      final side = width < 900 ? 33 : 30; // narrow windows need the room for the buttons at the right
      return SizedBox(
        height: Sizes.playerBar,
        child: Row(
          children: [
            Expanded(
              flex: side,
              child: s == null
                  ? const SizedBox.shrink()
                  : Row(
                      children: [
                        const SizedBox(width: 8),
                        GestureDetector(onTap: () => onPanel(SidePanelKind.playing), child: Cover(s.picture, size: 56)),
                        const SizedBox(width: 12),
                        Flexible(child: s.chapters.isEmpty ? _TitleArtist(s) : Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [_TitleArtist(s), const SizedBox(height: 2), ChapterStrip(p)])),
                        LikeButton(s, size: 18),
                      ],
                    ),
            ),
            Expanded(
              flex: 105 - 2 * side,
              child: Column(
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  SizedBox(height: 40, child: TransportButtons(p)),
                  const SizedBox(height: 6),
                  const Padding(padding: EdgeInsets.symmetric(horizontal: 8), child: WaveformSeekBar(height: 28)),
                ],
              ),
            ),
            Expanded(
              flex: side,
              child: IconButtonTheme(
                data: IconButtonThemeData(style: width < 1250 ? IconButton.styleFrom(fixedSize: const Size.square(32), minimumSize: Size.zero, padding: EdgeInsets.zero) : null),
                child: Row(
                mainAxisAlignment: MainAxisAlignment.end,
                children: [
                  // Songs have two more buttons than audiobooks, so the text needs a wider window. The 10 px match the space inside the buttons.
                  if (s != null && width > (s.spoken ? 1360 : 1500)) Flexible(child: Padding(padding: const EdgeInsets.only(right: 10), child: Text(signalPath(p), maxLines: 2, textAlign: TextAlign.right, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 10, color: s.lossless ? C.accent : C.dim)))),
                  if (!(s?.spoken ?? false)) SleepButton(p),
                  if (!(s?.spoken ?? false)) ValueListenableBuilder(
                    valueListenable: lyricsOpen,
                    builder: (_, on, _) => IconButton(iconSize: 20, tooltip: 'Lyrics', onPressed: toggleLyrics, icon: Icon(Icons.lyrics_outlined, color: on ? C.accent : C.dim)),
                  ),
                  for (final (kind, icon, name) in [if (width >= Sizes.rightPanelWidth) (SidePanelKind.playing, Icons.slideshow_rounded, 'Now playing'), (SidePanelKind.queue, Icons.queue_music_rounded, 'Queue'), (SidePanelKind.devices, Icons.speaker_group_outlined, 'Devices')])
                    IconButton(iconSize: 20, tooltip: name, onPressed: () => onPanel(kind), icon: Icon(icon, color: panel == kind || (kind == SidePanelKind.devices && (playingOn(p) != null || store.together != null)) ? C.accent : C.dim)),
                  VolumeControl(p),
                  const SizedBox(width: 16),
                ],
              )),
            ),
          ],
        ),
      );
    },
  );
}

class VolumeControl extends StatefulWidget {
  const VolumeControl(this.p, {super.key, this.wide = false});
  final PlayerView p;

  /// Takes all the width there is.
  final bool wide;
  @override
  State<VolumeControl> createState() => _VolumeControlState();
}

double _beforeMute = 1;
void toggleMute() {
  final v = store.player.value?.volume ?? 1;
  if (v > 0) _beforeMute = v;
  core.setVolume(volume: v > 0 ? 0 : _beforeMute);
}

class _VolumeControlState extends State<VolumeControl> {
  @override
  Widget build(BuildContext context) {
    // The ear hears loudness on a curve, so the slider follows the cube root.
    final v = widget.p.volume.clamp(0.0, 1.0);
    final shown = _root(v);
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        IconButton(iconSize: 20, tooltip: v == 0 ? 'Unmute' : 'Mute', onPressed: toggleMute, icon: Icon(v == 0 ? Icons.volume_off_rounded : (shown < .5 ? Icons.volume_down_rounded : Icons.volume_up_rounded))),
        if (widget.wide) Expanded(child: _slider(shown)) else SizedBox(
          width: switch (MediaQuery.sizeOf(context).width) { < 900 => 48, < 1000 => 80, _ => 100 },
          child: _slider(shown),
        ),
      ],
    );
  }

  Widget _slider(double shown) => SliderTheme(
    data: SliderThemeData(trackHeight: 4, thumbShape: const RoundSliderThumbShape(enabledThumbRadius: 6), overlayShape: SliderComponentShape.noOverlay, activeTrackColor: C.text, inactiveTrackColor: Colors.white.withValues(alpha: .3), thumbColor: C.text, trackShape: const RectangularSliderTrackShape()),
    child: Slider(value: shown, semanticFormatterCallback: (v) => 'Volume ${(v * 100).round()}%', onChanged: (x) => core.setVolume(volume: x > .995 ? 1 : x * x * x)),
  );

  double _root(double v) {
    var x = v == 0 ? 0.0 : .5;
    if (v == 0) return 0;
    for (var i = 0; i < 20; i++) {
      x -= (x * x * x - v) / (3 * x * x);
    }
    return x.clamp(0.0, 1.0);
  }
}

class _TitleArtist extends StatelessWidget {
  const _TitleArtist(this.s, {this.titleSize = 14, this.artistSize = 12});
  final SongView s;
  final double titleSize;
  final double artistSize;
  @override
  Widget build(BuildContext context) => Column(
    mainAxisAlignment: MainAxisAlignment.center,
    mainAxisSize: MainAxisSize.min,
    crossAxisAlignment: CrossAxisAlignment.start,
    children: [
      _Link(s.title, TextStyle(fontSize: titleSize, fontWeight: titleSize > 16 ? FontWeight.w700 : FontWeight.w500), () => openAlbum(s.albumKey)),
      const SizedBox(height: 2),
      _Link(s.artist, TextStyle(fontSize: artistSize, color: C.dim), () => openPage(ArtistPage(s.artistKey))),
    ],
  );
}

class _Link extends StatefulWidget {
  const _Link(this.text, this.style, this.onTap);
  final String text;
  final TextStyle style;
  final VoidCallback onTap;
  @override
  State<_Link> createState() => _LinkState();
}

class _LinkState extends State<_Link> {
  bool _over = false;
  @override
  Widget build(BuildContext context) => MouseRegion(
    cursor: SystemMouseCursors.click,
    onEnter: (_) => setState(() => _over = true),
    onExit: (_) => setState(() => _over = false),
    child: GestureDetector(
      onTap: widget.onTap,
      child: Text(widget.text, maxLines: 1, overflow: TextOverflow.ellipsis, style: widget.style.copyWith(decoration: _over ? TextDecoration.underline : null)),
    ),
  );
}

enum SidePanelKind { playing, queue, devices }

/// Right panel on desktop.
class SidePanel extends StatelessWidget {
  const SidePanel(this.kind, {super.key});
  final SidePanelKind kind;
  @override
  Widget build(BuildContext context) => Material(
    color: C.panel,
    child: switch (kind) {
      SidePanelKind.queue => const QueueView(),
      SidePanelKind.devices => const SizedBox.expand(child: DeviceList()),
      SidePanelKind.playing => ValueListenableBuilder(
        valueListenable: store.player,
        builder: (_, p, _) {
          final s = p?.song;
          if (s == null) return const Center(child: Text('Find something to play', style: TextStyle(color: C.dim)));
          return ListView(
            padding: const EdgeInsets.all(16),
            children: [
              Text(store.playingFrom.isEmpty ? s.album : store.playingFrom, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontWeight: FontWeight.w700)),
              const SizedBox(height: 16),
              Cover(s.picture, radius: 8),
              const SizedBox(height: 16),
              Row(children: [Expanded(child: _TitleArtist(s, titleSize: 24, artistSize: 16)), LikeButton(s)]),
              const SizedBox(height: 16),
              SongFacts(s, p!),
              if (s.chapters.isNotEmpty) ...[const SizedBox(height: 24), Text(s.spoken ? 'Chapters' : 'Tracklist', style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w700)), const SizedBox(height: 8), ChapterList(s)],
            ],
          );
        },
      ),
    },
  );
}

class SongFacts extends StatelessWidget {
  const SongFacts(this.s, this.p, {super.key, this.color = C.raised});
  final SongView s;
  final PlayerView p;
  final Color color;
  @override
  Widget build(BuildContext context) => Container(
    padding: const EdgeInsets.all(16),
    decoration: BoxDecoration(color: color, borderRadius: BorderRadius.circular(12)),
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(isEpisode(s) ? 'About this episode' : (s.spoken ? 'About this book' : 'About this song'), style: TextStyle(fontSize: 16, fontWeight: FontWeight.w700)),
        const SizedBox(height: 8),
        for (final (k, v) in [
          (isEpisode(s) ? 'Podcast' : (s.spoken ? 'Book' : 'Album'), s.album),
          if (s.year > 0) ('Year', '${s.year}'),
          if (s.genre.isNotEmpty) ('Genre', s.genre),
          if (s.bpm != null) ('BPM', '${s.bpm!.round()}'),
          if (s.musicalKey case final k?) ('Key', '$k (${keyName(k)})'),
          ('Quality', signalPath(p)),
          (s.servers.length > 1 ? 'Servers' : 'Server', s.servers.map(store.serverName).join(', ')),
        ])
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 4),
            child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [SizedBox(width: 72, child: Text(k, style: const TextStyle(color: C.dim))), Expanded(child: Text(v))]),
          ),
      ],
    ),
  );
}

class QueueView extends StatelessWidget {
  const QueueView({super.key});
  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([store.queue, store.player, store]),
    builder: (context, _) {
      final items = store.queue.value;
      final now = items.indexWhere((i) => i.uid == store.player.value?.uid);
      if (now < 0) return const Center(child: Text('The queue is empty', style: TextStyle(color: C.dim)));
      final next = items.sublist(now + 1);
      return CustomScrollView(
        slivers: [
          const SliverToBoxAdapter(child: Padding(padding: EdgeInsets.fromLTRB(16, 16, 16, 8), child: Text('Now playing', style: TextStyle(fontSize: 16, fontWeight: FontWeight.w700)))),
          SliverToBoxAdapter(child: _QueueRow(items[now].song, playing: true)),
          if (next.isNotEmpty) const SliverToBoxAdapter(child: Padding(padding: EdgeInsets.fromLTRB(16, 24, 16, 8), child: Text('Next up', style: TextStyle(fontSize: 16, fontWeight: FontWeight.w700)))),
          SliverReorderableList(
            itemCount: next.length,
            itemExtent: 64,
            onReorderItem: (from, to) => core.queueMove(uid: next[from].uid, to: now + 1 + to),
            itemBuilder: (context, i) => Dismissible(
              key: ValueKey(next[i].uid),
              direction: DismissDirection.endToStart,
              background: Container(color: C.error, alignment: Alignment.centerRight, padding: const EdgeInsets.only(right: 24), child: const Icon(Icons.delete_outline_rounded, color: Colors.black)),
              onDismissed: (_) => core.queueRemove(uid: next[i].uid),
              child: Material(
                color: Colors.transparent,
                child: InkWell(
                  onTap: () => store.canPlay(next[i].song) || (store.player.value?.device ?? '').isNotEmpty ? core.queueJump(uid: next[i].uid) : say(store.whyNot(next[i].song)),
                  child: _QueueRow(next[i].song, onRemove: () => core.queueRemove(uid: next[i].uid), handle: ReorderableDragStartListener(index: i, child: const MouseRegion(cursor: SystemMouseCursors.grab, child: Padding(padding: EdgeInsets.all(12), child: Icon(Icons.drag_handle_rounded, size: 20))))),
                ),
              ),
            ),
          ),
        ],
      );
    },
  );
}

class _QueueRow extends StatelessWidget {
  const _QueueRow(this.s, {this.playing = false, this.handle, this.onRemove});
  final SongView s;
  final bool playing;
  final Widget? handle;
  final VoidCallback? onRemove;

  /// Songs of a server that cannot be reached are greyed out.
  double get _dim => playing || store.canPlay(s) || (store.player.value?.device ?? '').isNotEmpty ? 1 : .4;
  @override
  Widget build(BuildContext context) => SizedBox(
    height: 64,
    child: Row(
      children: [
        const SizedBox(width: 16),
        Opacity(opacity: _dim, child: Cover(s.picture, size: 48)),
        const SizedBox(width: 12),
        Expanded(
          child: Opacity(opacity: _dim, child: Column(
            mainAxisAlignment: MainAxisAlignment.center,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(s.title, maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 16, color: playing ? C.accent : C.text)),
              Text(s.artist, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 13, color: C.dim)),
            ],
          )),
        ),
        if (onRemove != null && !isPhone(context)) IconButton(tooltip: 'Remove from queue', iconSize: 18, onPressed: onRemove, icon: const Icon(Icons.close_rounded)),
        ?handle,
        const SizedBox(width: 4),
      ],
    ),
  );
}

/// Speakers in the home, and devices signed in to the same servers. Tap one to move the music there.
class DeviceList extends StatefulWidget {
  const DeviceList({super.key});
  @override
  State<DeviceList> createState() => _DeviceListState();
}

class _DeviceListState extends State<DeviceList> {
  String? _busy;
  bool _searching = true;
  bool _controllable = core.controllable();

  @override
  void initState() {
    super.initState();
    attempt(core.findSpeakers);
    Future<void>.delayed(const Duration(seconds: 8), () {
      if (mounted) setState(() => _searching = false);
    });
  }

  Future<void> _use(core.SpeakerView s) async {
    if (s.closed) return say('${s.name} only accepts paired devices. Allow everyone on your network in its AirPlay settings.');
    final password = s.needsPassword ? await askName(s.name, label: 'Password', action: 'Connect', secret: true) : null;
    if (s.needsPassword && password == null) return;
    if (mounted) setState(() => _busy = s.id);
    await attempt(() => core.useSpeaker(id: s.id, password: password));
    if (mounted) setState(() => _busy = null);
  }

  Future<void> _add() async {
    final a = await askName('Add a speaker', label: 'IP address', action: 'Add');
    if (a != null) await attempt(() => core.addSpeaker(address: a));
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([store, store.player]),
    builder: (context, _) {
      final others = store.others;
      // Also set while that device is out of reach for a moment.
      final controlled = store.player.value?.device ?? '';
      final here = store.speaker == null && controlled.isEmpty;
      const heading = TextStyle(fontWeight: FontWeight.w700);
      const dim = TextStyle(color: C.dim);
      return ListView(
        shrinkWrap: true,
        padding: const EdgeInsets.symmetric(vertical: 8),
        children: [
          const TogetherSection(),
          ListTile(
            leading: Icon(here ? Icons.volume_up_rounded : (isPhone(context) ? Icons.smartphone_rounded : Icons.computer_rounded), color: here ? C.accent : null),
            title: Text('This device', style: here ? heading.copyWith(color: C.accent) : null),
            subtitle: controlled.isEmpty ? null : Text('Stop controlling $controlled', style: dim),
            onTap: here ? null : () => controlled.isNotEmpty ? attempt(core.control) : core.leaveSpeaker(),
          ),
          if (others.isNotEmpty) const Padding(padding: EdgeInsets.fromLTRB(16, 16, 16, 4), child: Text('Sonora on other devices', style: heading)),
          for (final d in others) _OtherDevice(d),
          if (others.isNotEmpty) const Padding(padding: EdgeInsets.fromLTRB(16, 16, 16, 4), child: Text('Speakers', style: heading)),
          for (final s in store.speakers)
            ListTile(
              leading: switch (s.kind) {
                _ when _busy == s.id => const SizedBox.square(dimension: 24, child: CircularProgressIndicator(strokeWidth: 2)),
                _ when s.active => const Icon(Icons.volume_up_rounded, color: C.accent),
                'cast' => const Icon(Icons.cast_rounded),
                'airplay' => const Icon(Icons.airplay_rounded),
                'group' => const Icon(Icons.speaker_group_rounded),
                _ => const Icon(Icons.speaker_rounded),
              },
              title: Text(s.name, style: s.active ? heading.copyWith(color: C.accent) : null),
              subtitle: Text(_busy == s.id ? 'Connecting' : switch (s.kind) { 'cast' => 'Google Cast', 'group' => 'Google Cast group', 'sonos' => 'Sonos', 'airplay' => 'AirPlay', _ => 'DLNA' }, style: dim),
              trailing: s.needsPassword ? const Icon(Icons.lock_outline_rounded, size: 18) : null,
              onTap: s.active || _busy != null ? null : () => _use(s),
            ),
          // The row stays when the search ends, so that nothing moves away from under a finger.
          if (store.speakers.isEmpty)
            ListTile(leading: _searching ? const SizedBox.square(dimension: 24, child: CircularProgressIndicator(strokeWidth: 2)) : const Icon(Icons.speaker_rounded, color: C.dim), title: Text(_searching ? 'Looking for speakers' : 'No speakers found', style: dim)),
          ListTile(leading: const Icon(Icons.add_rounded), title: const Text('Add a speaker by its address', style: dim), onTap: _add),
          SwitchListTile(
            title: const Text('Allow control from my other devices'),
            subtitle: const Text('Devices signed in as you can pause, pick songs and move the music.', style: dim),
            value: _controllable,
            onChanged: (on) async {
              await attempt(() => core.setControllable(on_: on));
              if (mounted) setState(() => _controllable = core.controllable());
            },
          ),
        ],
      );
    },
  );
}

/// Another device of the same person: control it, take its music, or send it the music from here.
class _OtherDevice extends StatelessWidget {
  const _OtherDevice(this.d);
  final core.DeviceView d;
  @override
  Widget build(BuildContext context) {
    final p = store.player.value;
    final has = d.title.isNotEmpty;
    Widget button(IconData icon, String text, VoidCallback run) => OutlinedButton.icon(
      onPressed: run,
      style: OutlinedButton.styleFrom(foregroundColor: C.text, side: const BorderSide(color: C.faint), visualDensity: VisualDensity.compact, padding: const EdgeInsets.symmetric(horizontal: 12)),
      icon: Icon(icon, size: 16),
      label: Text(text, style: const TextStyle(fontSize: 13)),
    );
    final buttons = [
      if (d.controllable && !d.controlled) button(Icons.settings_remote_rounded, 'Control', () => attempt(() => core.control(device: d.id))),
      if (d.controllable && has) button(Icons.download_rounded, 'Play here', () => attempt(() => core.takePlayback(device: d.id), done: 'Playing on this device')),
      if (!d.controlled && p?.song != null) button(Icons.upload_rounded, 'Move music there', () => attempt(() => core.transfer(device: d.id), done: 'Playing on ${d.name}')),
    ];
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        ListTile(
          leading: Icon(d.controlled ? Icons.volume_up_rounded : _deviceIcon(d), color: d.controlled ? C.accent : null),
          title: Text(d.name, style: d.controlled ? const TextStyle(fontWeight: FontWeight.w700, color: C.accent) : null),
          subtitle: Text(has ? '${d.playing ? 'Playing' : 'Paused'}: ${d.title}' : 'Nothing is playing', maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(color: C.dim)),
          trailing: !has
              ? null
              : Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    IconButton(tooltip: d.playing ? 'Pause ${d.name}' : 'Resume ${d.name}', onPressed: () => attempt(() => core.controlDevice(device: d.id, action: d.playing ? 'pause' : 'resume')), icon: Icon(d.playing ? Icons.pause_rounded : Icons.play_arrow_rounded)),
                    IconButton(tooltip: 'Next on ${d.name}', onPressed: () => attempt(() => core.controlDevice(device: d.id, action: 'next')), icon: const Icon(Icons.skip_next_rounded)),
                  ],
                ),
          onTap: d.controllable && !d.controlled ? () => attempt(() => core.control(device: d.id)) : null,
        ),
        if (d.controlled && isPhone(context) && p != null) Padding(padding: const EdgeInsets.fromLTRB(56, 0, 16, 4), child: VolumeControl(p, wide: true)),
        if (buttons.isNotEmpty) Padding(padding: const EdgeInsets.fromLTRB(56, 0, 16, 8), child: Wrap(spacing: 8, runSpacing: 4, children: buttons)),
      ],
    );
  }
}

/// Tells where the music plays, when that is not on this device alone, and who listens along.
class DeviceStrip extends StatelessWidget {
  const DeviceStrip({super.key, required this.onTap, this.height = 24});
  final VoidCallback onTap;
  final double height;

  /// Height on phones, where fingers need more room.
  static const phone = 40.0;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([store, store.player]),
    builder: (_, _) {
      final line = togetherLine();
      final on = playingOn(store.player.value), other = store.playingElsewhere;
      final bright = on != null || line != null, color = bright ? C.onAccent : C.text;
      return AnimatedSize(
        duration: Motion.pageIn,
        curve: Motion.standard,
        child: !bright && other == null
            ? const SizedBox(width: double.infinity)
            : Material(
                color: bright ? C.accent : C.raised,
                child: InkWell(
                  onTap: onTap,
                  child: Container(
                    height: height,
                    padding: EdgeInsets.symmetric(horizontal: height > 24 ? 16 : 24),
                    child: Row(
                      mainAxisAlignment: height > 24 ? MainAxisAlignment.start : MainAxisAlignment.end,
                      children: [
                        Icon(line != null ? Icons.group_rounded : on == null ? _deviceIcon(other!) : Icons.volume_up_rounded, size: 16, color: color),
                        const SizedBox(width: 6),
                        Flexible(child: Text(line ?? (on == null ? 'Playing on ${other!.name}: ${other.title}' : 'Playing on $on'), maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 13, fontWeight: FontWeight.w600, color: color))),
                      ],
                    ),
                  ),
                ),
              ),
      );
    },
  );
}

IconData _deviceIcon(core.DeviceView d) => d.kind == 'phone' ? Icons.smartphone_rounded : Icons.computer_rounded;

/// The speaker or the other device that the shown player belongs to, or null for this device.
String? playingOn(PlayerView? p) {
  if (p == null) return null;
  if (p.device.isNotEmpty) return p.device;
  return p.remote || store.speaker != null ? store.speaker?.name ?? 'a speaker' : null;
}

void phoneSheet(BuildContext context, Widget child, {bool tall = false}) => showModalBottomSheet<void>(
  context: context,
  useRootNavigator: true,
  isScrollControlled: true,
  builder: (c) => SafeArea(child: tall ? SizedBox(height: MediaQuery.sizeOf(c).height * .85, child: child) : child),
);

/// Small player above the tabs on phones. Swipe sideways to skip, and up to open.
class MiniPlayer extends StatelessWidget {
  const MiniPlayer({super.key, required this.p, required this.onOpen, this.onDrag, this.onDragEnd});
  final PlayerView p;
  final VoidCallback onOpen;
  final GestureDragUpdateCallback? onDrag;
  final GestureDragEndCallback? onDragEnd;
  @override
  Widget build(BuildContext context) {
    final s = p.song!;
    final on = playingOn(p);
    return CoverColor(
      picture: s.picture,
      builder: (context, color, child) => GestureDetector(
        onTap: onOpen,
        onVerticalDragUpdate: onDrag,
        onVerticalDragEnd: onDragEnd,
        onHorizontalDragEnd: (d) {
          final v = d.primaryVelocity ?? 0;
          if (v.abs() > 250) v < 0 ? core.nextSong() : core.previousSong();
        },
        child: Container(
          height: Sizes.miniPlayer,
          margin: const EdgeInsets.symmetric(horizontal: 8),
          clipBehavior: Clip.antiAlias,
          decoration: BoxDecoration(color: color, borderRadius: BorderRadius.circular(8)),
          child: child,
        ),
      ),
      child: Stack(
        children: [
          Row(
            children: [
              const SizedBox(width: 8),
              Cover(s.picture, size: 40),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  mainAxisAlignment: MainAxisAlignment.center,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(s.title, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 14, fontWeight: FontWeight.w700)),
                    Text(on == null ? s.artist : 'Playing on $on', maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 13, color: on != null ? C.accent : const Color(0xccffffff))),
                  ],
                ),
              ),
              IconButton(tooltip: 'Devices', onPressed: () => phoneSheet(context, const DeviceList()), icon: Icon(Icons.speaker_group_outlined, color: on != null ? C.accent : C.text)),
              LikeButton(s),
              IconButton(iconSize: 32, tooltip: p.playing ? 'Pause' : 'Play', onPressed: togglePlay, icon: Icon(p.playing ? Icons.pause_rounded : Icons.play_arrow_rounded, color: C.text)),
            ],
          ),
          Positioned(left: 8, right: 8, bottom: 0, child: LinearProgressIndicator(minHeight: 2, value: p.durationMs == 0 ? 0 : p.positionMs / p.durationMs, color: C.text, backgroundColor: Colors.white24, semanticsLabel: 'Progress')),
        ],
      ),
    );
  }
}

/// Full screen player on phones.
class FullPlayer extends StatefulWidget {
  const FullPlayer({super.key, required this.onClose, required this.onDrag, required this.onDragEnd});
  final VoidCallback onClose;
  final GestureDragUpdateCallback onDrag;
  final GestureDragEndCallback onDragEnd;
  @override
  State<FullPlayer> createState() => _FullPlayerState();
}

class _FullPlayerState extends State<FullPlayer> {
  PageController? _covers;
  bool _moving = false; // true while the code, not a finger, turns the page
  final _scroll = ScrollController();
  final _past = ValueNotifier(false); // the controls are scrolled away
  bool _pulled = false;

  /// How much of the first card shows below the controls. Tall enough to swipe
  /// or tap above the area where the phone takes a swipe as its home gesture.
  static double _peek(double height) => math.min(96, height * .12);

  /// Pulling down at the top closes the player.
  bool _scrolled(ScrollNotification n) {
    if (n.metrics.axis != Axis.vertical || n.depth != 0) return false;
    _past.value = n.metrics.pixels > n.metrics.viewportDimension - _peek(n.metrics.viewportDimension) - 82;
    if (n is OverscrollNotification && n.dragDetails != null && n.overscroll < 0) {
      _pulled = true;
      widget.onDrag(n.dragDetails!);
    } else if (_pulled && n is ScrollUpdateNotification && n.dragDetails != null) {
      widget.onDrag(n.dragDetails!);
    } else if (_pulled && n is ScrollEndNotification) {
      _pulled = false;
      widget.onDragEnd(n.dragDetails ?? DragEndDetails());
    }
    return false;
  }

  @override
  void initState() {
    super.initState();
    store.player.addListener(_follow);
    store.queue.addListener(_follow);
  }

  @override
  void dispose() {
    store.player.removeListener(_follow);
    store.queue.removeListener(_follow);
    _covers?.dispose();
    _scroll.dispose();
    _past.dispose();
    super.dispose();
  }

  int get _index => store.queue.value.indexWhere((i) => i.uid == store.player.value?.uid);

  Future<void> _follow() async {
    final c = _covers, i = _index;
    if (c == null || !c.hasClients || i < 0 || _moving || c.position.isScrollingNotifier.value) return;
    final at = c.page?.round() ?? i;
    if (at == i) return;
    _moving = true;
    if ((at - i).abs() == 1) {
      await c.animateToPage(i, duration: Motion.playerClose, curve: Motion.standard);
    } else {
      c.jumpToPage(i);
    }
    _moving = false;
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([store.player, store.queue]),
    builder: (context, _) {
      final p = store.player.value, s = p?.song;
      if (p == null || s == null) return const SizedBox.shrink();
      final queue = store.queue.value;
      _covers ??= PageController(initialPage: _index < 0 ? 0 : _index);
      return CoverColor(
        picture: s.picture,
        builder: (context, color, child) => DecoratedBox(
          decoration: BoxDecoration(gradient: LinearGradient(begin: Alignment.topCenter, end: Alignment.bottomCenter, colors: [color, Color.lerp(color, C.panel, .85)!])),
          child: child,
        ),
        child: Material(
          color: Colors.transparent,
          child: SafeArea(
            child: LayoutBuilder(
              builder: (context, box) => Stack(children: [ScrollConfiguration(
                behavior: ScrollConfiguration.of(context).copyWith(overscroll: false, scrollbars: false, dragDevices: PointerDeviceKind.values.toSet()),
                child: NotificationListener<ScrollNotification>(
                onNotification: _scrolled,
                child: ListView(
                  controller: _scroll,
                  physics: const AlwaysScrollableScrollPhysics(parent: ClampingScrollPhysics()),
                  padding: const EdgeInsets.only(bottom: 24),
                  children: [
                    // The first card peeks in below, so people know that there is more.
                    SizedBox(height: box.maxHeight - _peek(box.maxHeight), child: Column(children: [
                    Row(
                      children: [
                        IconButton(tooltip: 'Close player', color: C.text, iconSize: 32, onPressed: widget.onClose, icon: const Icon(Icons.keyboard_arrow_down_rounded)),
                        Expanded(child: Text(store.playingFrom.isEmpty ? s.album : store.playingFrom, textAlign: TextAlign.center, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 13, fontWeight: FontWeight.w700))),
                        IconButton(tooltip: 'More options', color: C.text, onPressed: () => songMenu(context, [s], extra: [(Icons.bedtime_outlined, 'Sleep timer', () => sleepMenu(context, p)), (Icons.info_outline_rounded, 'About this song', () => phoneSheet(context, Padding(padding: const EdgeInsets.all(16), child: SongFacts(s, p))))]), icon: const Icon(Icons.more_vert_rounded)),
                      ],
                    ),
                    Expanded(
                      child: NotificationListener<ScrollEndNotification>(
                        onNotification: (_) {
                          final page = _covers!.page?.round();
                          if (!_moving && page != null && page < queue.length && page != _index) core.queueJump(uid: queue[page].uid);
                          return false;
                        },
                        child: PageView.builder(
                          controller: _covers,
                          itemCount: queue.length,
                          itemBuilder: (_, i) => Padding(padding: const EdgeInsets.symmetric(horizontal: 24), child: Center(child: Cover(queue[i].song.picture, radius: 8))),
                        ),
                      ),
                    ),
                    Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 24),
                      child: Column(
                        children: [
                          Row(children: [Expanded(child: _TitleArtist(s, titleSize: 22, artistSize: 16)), LikeButton(s, size: 28)]),
                          if (s.chapters.isEmpty) const SizedBox(height: 16) else ChapterStrip(p, large: true),
                          const WaveformSeekBar(height: 48, timesBelow: true),
                          const SizedBox(height: 8),
                          TransportButtons(p, large: true),
                          const SizedBox(height: 8),
                          Row(
                            children: [
                              IconButton(tooltip: 'Devices', onPressed: () => phoneSheet(context, const DeviceList()), icon: Icon(Icons.speaker_group_outlined, color: playingOn(p) != null ? C.accent : null)),
                              Expanded(child: Text(playingOn(p) == null ? signalPath(p) : 'Playing on ${playingOn(p)}', maxLines: 2, overflow: TextOverflow.ellipsis, textAlign: TextAlign.center, style: TextStyle(fontSize: 12, color: playingOn(p) != null ? C.accent : (s.lossless ? C.text : C.dim)))),
                              if (s.spoken)
                                IconButton(tooltip: 'Chapters', onPressed: s.chapters.isEmpty ? null : () => phoneSheet(context, SingleChildScrollView(child: ChapterList(s)), tall: true), icon: const Icon(Icons.toc_rounded))
                              else
                                IconButton(tooltip: 'Lyrics', onPressed: () => phoneSheet(context, const LyricsView(), tall: true), icon: const Icon(Icons.lyrics_outlined)),
                              IconButton(tooltip: 'Queue', onPressed: () => phoneSheet(context, const QueueView(), tall: true), icon: const Icon(Icons.queue_music_rounded)),
                            ],
                          ),
                          const SizedBox(height: 4),
                        ],
                      ),
                    ),
                    ])),
                    Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 16),
                      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                        if (!s.spoken) LyricsCard(s, key: ValueKey(s.key), onTap: () => phoneSheet(context, const LyricsView(), tall: true)),
                        if (!isEpisode(s) && !s.spoken) ...[_ArtistCard(s, onOpen: () { widget.onClose(); openPage(ArtistPage(s.artistKey)); }), const SizedBox(height: 16)],
                        SongFacts(s, p, color: const Color(0x40000000)),
                      ]),
                    ),
                  ],
                ),
              )),
              ValueListenableBuilder(
                valueListenable: _past,
                builder: (_, past, child) => IgnorePointer(ignoring: !past, child: AnimatedOpacity(opacity: past ? 1 : 0, duration: Motion.hover, child: child)),
                child: MiniPlayer(p: p, onOpen: () => _scroll.animateTo(0, duration: Motion.playerOpen, curve: Motion.standard)),
              ),
              ]),
            ),
          ),
        ),
      );
    },
  );
}

class _ArtistCard extends StatelessWidget {
  const _ArtistCard(this.song, {required this.onOpen});
  final SongView song;
  final VoidCallback onOpen;
  @override
  Widget build(BuildContext context) {
    final a = store.artists.where((a) => a.key == song.artistKey).firstOrNull;
    return Material(
      color: const Color(0x40000000),
      borderRadius: BorderRadius.circular(12),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onOpen,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (a?.picture != null) SizedBox(height: 220, width: double.infinity, child: FittedBox(fit: BoxFit.cover, clipBehavior: Clip.hardEdge, child: Cover(a!.picture, size: 320))),
            Padding(
              padding: const EdgeInsets.all(16),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                spacing: 4,
                children: [
                  const Text('About the artist', style: TextStyle(fontSize: 16, fontWeight: FontWeight.w700)),
                  const SizedBox(height: 4),
                  Text(a?.name ?? song.artist, style: const TextStyle(fontSize: 20, fontWeight: FontWeight.w700)),
                  if (a != null) Text('${count(a.albums.length, 'album')} in your library', style: const TextStyle(color: Color(0xccffffff))),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// Keys that work anywhere except in a text field.
bool handleKey(KeyEvent e, {required VoidCallback onSearch}) {
  if (e is! KeyDownEvent) return false;
  final focus = FocusManager.instance.primaryFocus?.context;
  final typing = focus?.widget is EditableText || focus?.findAncestorWidgetOfExactType<EditableText>() != null;
  final k = HardwareKeyboard.instance;
  final ctrl = k.isControlPressed || k.isMetaPressed;
  final key = e.logicalKey;
  if (ctrl && (key == LogicalKeyboardKey.keyK || key == LogicalKeyboardKey.keyL)) {
    onSearch();
    return true;
  }
  if (typing) return false;
  final p = store.player.value;
  if (p?.song == null) return false;
  if (key == LogicalKeyboardKey.space && !ctrl) {
    togglePlay();
  } else if (ctrl && key == LogicalKeyboardKey.arrowRight) {
    core.nextSong();
  } else if (ctrl && key == LogicalKeyboardKey.arrowLeft) {
    core.previousSong();
  } else if (ctrl && key == LogicalKeyboardKey.keyS) {
    core.setShuffle(on_: !p!.shuffle);
  } else if (ctrl && key == LogicalKeyboardKey.keyR) {
    core.setRepeat(mode: RepeatMode.values[(p!.repeat.index + 1) % 3]);
  } else if (key == LogicalKeyboardKey.keyM && !ctrl) {
    toggleMute();
  } else if (k.isShiftPressed && key == LogicalKeyboardKey.arrowRight) {
    core.seek(ms: store.positionNow() + 5000);
  } else if (k.isShiftPressed && key == LogicalKeyboardKey.arrowLeft) {
    core.seek(ms: (store.positionNow() - 5000).clamp(0, 1 << 30));
  } else {
    return false;
  }
  return true;
}

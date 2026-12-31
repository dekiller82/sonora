import 'dart:io';

import 'dart:typed_data';

import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../src/rust/api/cache.dart' as cache;
import '../src/rust/api/downloads.dart' as keep;
import '../theme.dart';
import '../widgets/common.dart';

const _presets = <(String, List<double>)>[
  ('Flat', [0, 0, 0, 0, 0, 0]),
  ('Bass booster', [6, 5, 2, 0, 0, 0]),
  ('Bass reducer', [-6, -5, -2, 0, 0, 0]),
  ('Classical', [3, 2, 0, 0, 1, 3]),
  ('Dance', [5, 4, 0, 1, 3, 3]),
  ('Electronic', [5, 3, -1, 1, 2, 4]),
  ('Hip-hop', [5, 4, 1, -1, 1, 2]),
  ('Jazz', [3, 2, 1, -1, 1, 3]),
  ('Pop', [-1, 1, 3, 3, 1, -1]),
  ('Rock', [4, 3, -1, -1, 2, 4]),
  ('Small speakers', [5, 4, 2, 0, -2, -3]),
  ('Spoken word', [-4, -1, 2, 4, 3, -1]),
  ('Treble booster', [0, 0, 0, 1, 4, 6]),
  ('Vocal booster', [-2, -1, 2, 4, 3, 0]),
];

const _levels = <(String, double)>[('Loud', -11), ('Normal', -14), ('Quiet', -19)];

/// Crossfade, volume levelling and the equaliser.
class SoundSettings extends StatefulWidget {
  const SoundSettings({super.key});
  @override
  State<SoundSettings> createState() => _SoundSettingsState();
}

class _SoundSettingsState extends State<SoundSettings> {
  late core.SoundView _s = core.sound();
  final _hz = core.equalizerBands();

  void _set({double? crossfade, double? Function()? level, List<double>? bands, bool save = true}) {
    setState(() => _s = core.SoundView(crossfade: crossfade ?? _s.crossfade, level: level == null ? _s.level : level(), bands: Float64List.fromList(bands ?? _s.bands), speed: _s.speed));
    if (save) attempt(() => core.setSound(sound: _s));
  }

  @override
  Widget build(BuildContext context) {
    final flat = _s.bands.every((b) => b == 0);
    final preset = _presets.where((p) => [for (var i = 0; i < 6; i++) p.$2[i] == _s.bands[i]].every((x) => x)).firstOrNull;
    return Column(
      children: [
        ListTile(
          leading: const Icon(Icons.join_full_rounded),
          title: const Text('Crossfade songs'),
          subtitle: Text(_s.crossfade == 0 ? 'Off. Songs follow each other without a gap.' : '${_s.crossfade.round()} seconds. Songs that follow each other on an album stay untouched.', style: const TextStyle(color: C.dim)),
        ),
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 48),
          child: Slider(value: _s.crossfade, max: 12, divisions: 12, label: '${_s.crossfade.round()} s', semanticFormatterCallback: (v) => '${v.round()} seconds', onChanged: (v) => _set(crossfade: v, save: false), onChangeEnd: (v) => _set(crossfade: v)),
        ),
        SwitchListTile(
          secondary: const Icon(Icons.graphic_eq_rounded),
          title: const Text('Same volume for all songs'),
          subtitle: Text(_s.level == null ? 'Off. Every sample plays exactly as it is in the file.' : 'Albums keep the difference between quiet and loud songs.', style: const TextStyle(color: C.dim)),
          value: _s.level != null,
          onChanged: (on) => _set(level: () => on ? -14 : null),
        ),
        if (_s.level != null)
          Padding(
            padding: const EdgeInsets.fromLTRB(56, 0, 16, 8),
            child: Align(alignment: Alignment.centerLeft, child: Wrap(spacing: 8, children: [for (final (name, v) in _levels) IntrinsicWidth(child: FilterPill(name, on: _s.level == v, onTap: () => _set(level: () => v)))])),
          ),
        ListTile(
          leading: const Icon(Icons.tune_rounded),
          title: const Text('Equaliser'),
          subtitle: Text(flat ? 'Off' : (preset?.$1 ?? 'Your own'), style: const TextStyle(color: C.dim)),
          trailing: PopupMenuButton<List<double>>(
            tooltip: 'Presets',
            onSelected: (b) => _set(bands: b),
            itemBuilder: (_) => [for (final (name, b) in _presets) PopupMenuItem(value: b, height: 40, child: Text(name))],
            child: const Padding(padding: EdgeInsets.all(12), child: Text('Presets', style: TextStyle(color: C.accent, fontWeight: FontWeight.w700))),
          ),
        ),
        Container(
          constraints: const BoxConstraints(maxWidth: 560),
          height: 220,
          margin: const EdgeInsets.fromLTRB(16, 0, 16, 16),
          padding: const EdgeInsets.symmetric(vertical: 12),
          decoration: BoxDecoration(color: C.raised, borderRadius: BorderRadius.circular(12)),
          child: Row(
            children: [
              for (final (i, hz) in _hz.indexed)
                Expanded(
                  child: Column(
                    children: [
                      Text('${_s.bands[i] > 0 ? '+' : ''}${_s.bands[i].round()}', style: const TextStyle(fontSize: 12)),
                      Expanded(
                        child: RotatedBox(
                          quarterTurns: 3,
                          child: Slider(
                            value: _s.bands[i],
                            min: -12,
                            max: 12,
                            semanticFormatterCallback: (v) => '${_name(hz)}: ${v.round()} decibels',
                            onChanged: (v) => _set(bands: [for (var j = 0; j < _s.bands.length; j++) j == i ? v.roundToDouble() : _s.bands[j]]),
                          ),
                        ),
                      ),
                      Text(_name(hz), style: const TextStyle(fontSize: 12, color: C.dim)),
                    ],
                  ),
                ),
            ],
          ),
        ),
      ],
    );
  }

  static String _name(int hz) => hz < 1000 ? '$hz Hz' : '${(hz / 1000).toStringAsFixed(hz % 1000 == 0 ? 0 : 1)} kHz';
}

/// Chooses between the original files and small copies that the server makes.
class QualitySettings extends StatefulWidget {
  const QualitySettings({super.key});
  @override
  State<QualitySettings> createState() => _QualitySettingsState();
}

class _QualitySettingsState extends State<QualitySettings> {
  static const _choices = [(0, 'Original'), (256, 'High'), (160, 'Normal'), (96, 'Low')];
  core.StreamQuality _q = core.quality();

  void _set({int? home, int? mobile}) {
    setState(() => _q = core.StreamQuality(home: home ?? _q.home, mobile: mobile ?? _q.mobile));
    attempt(() async => core.setQuality(q: _q));
  }

  Widget _row(IconData icon, String title, int now, void Function(int) set) => ListTile(
    leading: Icon(icon),
    title: Text(title),
    subtitle: Text(now == 0 ? 'The original files, with nothing taken away' : 'Smaller copies in Opus, $now kbps, about ${(now * 0.0075).toStringAsFixed(1)} MB a minute', style: const TextStyle(color: C.dim)),
    trailing: DropdownButton<int>(
      value: now,
      underline: const SizedBox.shrink(),
      items: [for (final (v, name) in _choices) DropdownMenuItem(value: v, child: Text(name))],
      onChanged: (v) => set(v!),
    ),
  );

  @override
  Widget build(BuildContext context) => Column(
    children: [
      _row(Icons.high_quality_outlined, Platform.isAndroid ? 'Quality on Wi-Fi' : 'Streaming quality', _q.home, (v) => _set(home: v)),
      if (Platform.isAndroid) _row(Icons.signal_cellular_alt_rounded, 'Quality on mobile data', _q.mobile, (v) => _set(mobile: v)),
      if (Platform.isAndroid) const SongCacheSetting(),
      if (Platform.isAndroid)
        SwitchListTile(
          secondary: const Icon(Icons.wifi_rounded),
          title: const Text('Download only on Wi-Fi'),
          subtitle: Text(keep.mobileDownloads() ? 'Off. Downloads can use mobile data.' : 'Downloads wait until the connection does not count data.', style: const TextStyle(color: C.dim)),
          value: !keep.mobileDownloads(),
          onChanged: (on) => setState(() => keep.setMobileDownloads(on_: !on)),
        ),
    ],
  );
}

/// How much room streamed songs may take, so that playing them again uses no data.
class SongCacheSetting extends StatefulWidget {
  const SongCacheSetting({super.key});
  @override
  State<SongCacheSetting> createState() => _SongCacheSettingState();
}

class _SongCacheSettingState extends State<SongCacheSetting> {
  static const _choices = [(0, 'Off'), (500, '500 MB'), (1000, '1 GB'), (2000, '2 GB'), (5000, '5 GB'), (10000, '10 GB'), (20000, '20 GB')];
  int _limit = cache.songCache();
  int? _used;

  @override
  void initState() {
    super.initState();
    _measure();
  }

  Future<void> _measure() async {
    final used = await cache.songCacheUsed();
    if (mounted) setState(() => _used = used);
  }

  Future<void> _set(int mb) async {
    setState(() => _limit = mb);
    await attempt(() => cache.setSongCache(mb: mb));
    await _measure();
  }

  @override
  Widget build(BuildContext context) => ListTile(
    leading: const Icon(Icons.replay_circle_filled_rounded),
    title: const Text('Keep played songs'),
    subtitle: Text(_limit == 0 ? 'Playing a song again streams it again' : 'Playing them again uses no data${_used == null ? '' : ', $_used MB in use'}', style: const TextStyle(color: C.dim)),
    trailing: DropdownButton<int>(
      value: _limit,
      underline: const SizedBox.shrink(),
      items: [for (final (v, name) in _choices) DropdownMenuItem(value: v, child: Text(name))],
      onChanged: (v) => _set(v!),
    ),
  );
}

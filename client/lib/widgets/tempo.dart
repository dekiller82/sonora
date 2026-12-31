import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' show SongView;
import '../state.dart';
import '../theme.dart';
import 'common.dart';
import 'player.dart' show phoneSheet;

/// Every key, in the Camelot notation that DJ programs use. Neighbours mix well, also 12 and 1.
final allKeys = [for (final letter in ['A', 'B']) for (var n = 1; n <= 12; n++) '$n$letter'];

const _minor = ['A♭', 'E♭', 'B♭', 'F', 'C', 'G', 'D', 'A', 'E', 'B', 'F♯', 'D♭'];
const _major = ['B', 'F♯', 'D♭', 'A♭', 'E♭', 'B♭', 'F', 'C', 'G', 'D', 'A', 'E'];

/// For example "A minor" for 8A.
String keyName(String key) {
  final n = int.parse(key.substring(0, key.length - 1)) - 1;
  return key.endsWith('A') ? '${_minor[n]} minor' : '${_major[n]} major';
}

/// For example "174 BPM • 8A". Empty when the song has neither tag.
String tempoText(SongView s) => [if (s.bpm != null) '${s.bpm!.round()} BPM', ?s.musicalKey].join(' • ');

/// The tempo comes first, because long names of artists are cut off.
String tempoAndArtist(SongView s) => [tempoText(s), s.artist].where((t) => t.isNotEmpty).join(' • ');

/// Place of a key when sorted: 1A, 1B, 2A and so on.
int _keyPlace(String key) => int.parse(key.substring(0, key.length - 1)) * 2 + (key.endsWith('B') ? 1 : 0);

/// Orders by tempo or by key, and then by the other one. Songs without the tag come last in both directions.
List<SongView> sortByTempo(Iterable<SongView> songs, {required bool byKey, required bool backward}) {
  final list = [for (final s in songs) (s, s.bpm, s.musicalKey == null ? null : _keyPlace(s.musicalKey!), s.title.toLowerCase())];
  int compare(num? a, num? b, int way) => a == null || b == null ? (a == null ? 1 : 0) - (b == null ? 1 : 0) : a.compareTo(b) * way;
  final way = backward ? -1 : 1;
  list.sort((a, b) {
    var c = byKey ? compare(a.$3, b.$3, way) : compare(a.$2, b.$2, way);
    if (c == 0) c = byKey ? compare(a.$2, b.$2, 1) : compare(a.$3, b.$3, 1);
    return c != 0 ? c : a.$4.compareTo(b.$4);
  });
  return [for (final x in list) x.$1];
}

/// Narrows the whole library to a tempo and to keys.
class TempoFilter {
  const TempoFilter({this.from = lowest, this.to = highest, this.halfDouble = false, this.noBpm = false, this.keys = const {}, this.nearKeys = false, this.noKey = false});

  /// The ends of the slider also stand for everything beyond them.
  static const lowest = 60, highest = 200;
  final int from;
  final int to;
  final bool halfDouble;
  final bool noBpm;
  final Set<String> keys;
  final bool nearKeys;
  final bool noKey;

  TempoFilter copy({int? from, int? to, bool? halfDouble, bool? noBpm, Set<String>? keys, bool? nearKeys, bool? noKey}) =>
      TempoFilter(from: from ?? this.from, to: to ?? this.to, halfDouble: halfDouble ?? this.halfDouble, noBpm: noBpm ?? this.noBpm, keys: keys ?? this.keys, nearKeys: nearKeys ?? this.nearKeys, noKey: noKey ?? this.noKey);

  bool get anyTempo => from <= lowest && to >= highest;
  bool get on => !anyTempo || noBpm || keys.isNotEmpty || noKey;

  String get tempo => noBpm
      ? 'No BPM'
      : anyTempo
      ? 'Any tempo'
      : from <= lowest
      ? 'Up to $to BPM'
      : to >= highest
      ? '$from BPM and up'
      : from == to
      ? '$from BPM'
      : '$from–$to BPM';

  String get key {
    if (noKey) return 'No key';
    if (keys.isEmpty) return 'Any key';
    final sorted = keys.toList()..sort((a, b) => _keyPlace(a).compareTo(_keyPlace(b)));
    return '${sorted.length > 3 ? '${sorted.length} keys' : sorted.join(', ')}${nearKeys ? ' +' : ''}';
  }

  String get label => !on ? 'BPM and key' : [if (!anyTempo || noBpm) tempo, if (keys.isNotEmpty || noKey) key].join(' • ');
}

void pickTempo(BuildContext context) => isPhone(context)
    ? phoneSheet(context, const SingleChildScrollView(child: TempoPicker()))
    : showDialog<void>(
        context: context,
        builder: (_) => const Dialog(child: SizedBox(width: 440, child: SingleChildScrollView(child: TempoPicker()))),
      );

class TempoPicker extends StatefulWidget {
  const TempoPicker({super.key});
  @override
  State<TempoPicker> createState() => _TempoPickerState();
}

class _TempoPickerState extends State<TempoPicker> {
  late TempoFilter _f = store.tempo;

  void _set(TempoFilter f) {
    setState(() => _f = f);
    store.setFilter(() => store.tempo = f);
  }

  @override
  Widget build(BuildContext context) {
    const heading = TextStyle(fontSize: 16, fontWeight: FontWeight.w700);
    const dim = TextStyle(color: C.dim, fontSize: 13);
    Widget title(String name, String value) => Padding(
      padding: const EdgeInsets.symmetric(horizontal: 16),
      child: Row(children: [Expanded(child: Text(name, style: heading)), Text(value, style: const TextStyle(color: C.accent, fontWeight: FontWeight.w700))]),
    );
    Widget choice(String text, String about, bool on, ValueChanged<bool>? set) => SwitchListTile(
      dense: true,
      contentPadding: const EdgeInsets.symmetric(horizontal: 16),
      title: Text(text, style: const TextStyle(fontSize: 14)),
      subtitle: Text(about, style: dim),
      value: on,
      onChanged: set,
    );
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 16),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          title('BPM', _f.tempo),
          RangeSlider(
            values: RangeValues(_f.from.toDouble(), _f.to.toDouble()),
            min: TempoFilter.lowest.toDouble(),
            max: TempoFilter.highest.toDouble(),
            divisions: TempoFilter.highest - TempoFilter.lowest,
            semanticFormatterCallback: (v) => '${v.round()} BPM',
            // The list follows when the finger lets go.
            onChanged: _f.noBpm ? null : (v) => setState(() => _f = _f.copy(from: v.start.round(), to: v.end.round())),
            onChangeEnd: (_) => _set(_f),
          ),
          choice('Half and double tempo too', '174 also finds songs tagged 87', _f.halfDouble, _f.noBpm ? null : (v) => _set(_f.copy(halfDouble: v))),
          choice('Only songs without BPM', 'To find what is not tagged yet', _f.noBpm, (v) => _set(_f.copy(noBpm: v))),
          const SizedBox(height: 16),
          title('Key', _f.key),
          const SizedBox(height: 8),
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 16),
            child: LayoutBuilder(
              builder: (_, box) {
                final columns = box.maxWidth < 400 ? 6 : 12, gap = columns == 12 ? 4.0 : 8.0;
                final width = (box.maxWidth - gap * (columns - 1)) / columns - .01;
                return Wrap(
                  spacing: gap,
                  runSpacing: 8,
                  children: [
                    for (final k in allKeys)
                      SizedBox(
                        width: width,
                        child: _KeyButton(k, on: _f.keys.contains(k), onTap: _f.noKey ? null : () => _set(_f.copy(keys: _f.keys.contains(k) ? _f.keys.difference({k}) : {..._f.keys, k}))),
                      ),
                  ],
                );
              },
            ),
          ),
          const SizedBox(height: 8),
          choice('Keys that mix well too', '8A also finds 7A, 9A and 8B', _f.nearKeys, _f.noKey ? null : (v) => _set(_f.copy(nearKeys: v))),
          choice('Only songs without a key', 'To find what is not tagged yet', _f.noKey, (v) => _set(_f.copy(noKey: v))),
          const SizedBox(height: 8),
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 16),
            child: Row(
              children: [
                Expanded(child: ListenableBuilder(listenable: store, builder: (_, _) => Text(count(store.songs.length, 'song'), style: const TextStyle(color: C.dim)))),
                TextButton(onPressed: _f.on ? () => _set(const TempoFilter()) : null, child: const Text('Clear')),
                const SizedBox(width: 8),
                FilledButton(onPressed: () => Navigator.pop(context), child: const Text('Done')),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class _KeyButton extends StatelessWidget {
  const _KeyButton(this.name, {required this.on, required this.onTap});
  final String name;
  final bool on;
  final VoidCallback? onTap;
  @override
  Widget build(BuildContext context) => Tooltip(
    message: keyName(name),
    excludeFromSemantics: true,
    child: Semantics(
      selected: on,
      button: true,
      label: '$name, ${keyName(name)}',
      excludeSemantics: true,
      child: Material(
        color: on ? C.accent : Colors.white.withValues(alpha: .1),
        borderRadius: BorderRadius.circular(6),
        child: InkWell(
          borderRadius: BorderRadius.circular(6),
          onTap: onTap,
          child: SizedBox(
            height: 36,
            child: Center(child: Text(name, textScaler: TextScaler.noScaling, style: TextStyle(fontSize: 12, fontWeight: FontWeight.w700, color: on ? C.onAccent : (onTap == null ? C.dim : C.text)))),
          ),
        ),
      ),
    ),
  );
}

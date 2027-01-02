import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../src/rust/api/smart.dart' as core;
import '../src/rust/api/smart.dart' show SmartAge, SmartPlaylistInfo, SmartRules, SmartSort;
import '../state.dart';
import '../theme.dart';
import '../widgets/common.dart';
import '../widgets/player.dart' show phoneSheet;
import '../widgets/sort.dart';

/// Tells playlists that fill themselves apart from others.
const smartIcon = Icons.auto_awesome_rounded;

const _sorts = [
  SortOption.date(SmartSort.added, 'Date added'),
  SortOption.text(SmartSort.title, 'Title'),
  SortOption.text(SmartSort.artist, 'Artist'),
  SortOption.date(SmartSort.year, 'Year'),
  SortOption(SmartSort.plays, 'Number of plays', 'Most first', 'Fewest first'),
  SortOption(SmartSort.played, 'Last played', 'Latest first', 'Longest ago first'),
  SortOption(SmartSort.random, 'Random', 'New each time', 'New each time'),
];

const _periods = {7: 'week', 30: 'month', 90: '3 months', 180: '6 months', 365: 'year', 730: '2 years'};
String _period(int days) => _periods[days] ?? count(days, 'day');

/// The rules in a few words, for example "Liked • Jazz • Not played in the last 3 months".
String describe(SmartRules r) {
  final (from, to) = (r.yearFrom, r.yearTo);
  final (least, most) = (r.playsFrom, r.playsTo);
  final parts = [
    if (r.liked != null) r.liked! ? 'Liked' : 'Not liked',
    if (r.genres.isNotEmpty) r.genres.join(' or '),
    if (from != null && to != null) from == to ? '$from' : '$from–$to' else if (from != null) 'From $from' else if (to != null) 'Up to $to',
    if (r.added case final a?) '${a.longer ? 'Not added' : 'Added'} in the last ${_period(a.days)}',
    if (least != null && most != null) least == most ? 'Played ${count(least, 'time')}' : 'Played $least–$most times' else if (least != null) 'Played at least ${count(least, 'time')}' else if (most != null) 'Played at most ${count(most, 'time')}',
    if (r.played case final a?) '${a.longer ? 'Not played' : 'Played'} in the last ${_period(a.days)}',
  ];
  return parts.isEmpty ? 'All songs' : parts.join(' • ');
}

const _new = SmartRules(genres: [], sort: SmartSort.added, backward: false, limit: 100);

void newSmart() {
  if (core.smartServers().isEmpty) return say('Update your server to make smart playlists.');
  _open(const SmartEditor());
}

void editSmart(SmartPlaylistInfo p) => _open(SmartEditor(of: p));

void _open(Widget editor) {
  final context = rootNavigator.currentContext!;
  isPhone(context)
      ? phoneSheet(context, Padding(padding: const EdgeInsets.only(bottom: 8), child: editor), tall: true)
      : showDialog<void>(context: context, builder: (_) => Dialog(child: SizedBox(width: 480, child: editor)));
}

class SmartEditor extends StatefulWidget {
  const SmartEditor({super.key, this.of});

  /// Nothing for a new one.
  final SmartPlaylistInfo? of;
  @override
  State<SmartEditor> createState() => _SmartEditorState();
}

class _SmartEditorState extends State<SmartEditor> {
  late final SmartRules _start = widget.of?.rules ?? _new;
  late final _name = TextEditingController(text: widget.of?.name);
  late final _yearFrom = _number(_start.yearFrom), _yearTo = _number(_start.yearTo);
  late final _playsFrom = _number(_start.playsFrom), _playsTo = _number(_start.playsTo);
  late final _limit = _number(_start.limit);
  late bool? _liked = _start.liked;
  late List<String> _genres = _start.genres;
  late SmartAge? _added = _start.added, _played = _start.played;
  late SmartSort _sort = _start.sort;
  late bool _backward = _start.backward;
  final List<String> _servers = core.smartServers();
  late String _server = widget.of?.server ?? _servers.first;
  bool _saving = false;
  int? _found;
  int _asked = 0;
  Timer? _wait;

  TextEditingController _number(int? n) => TextEditingController(text: n?.toString())..addListener(_count);

  @override
  void initState() {
    super.initState();
    _count();
  }

  @override
  void dispose() {
    _wait?.cancel();
    for (final c in [_name, _yearFrom, _yearTo, _playsFrom, _playsTo, _limit]) {
      c.dispose();
    }
    super.dispose();
  }

  SmartRules get _rules {
    final limit = int.tryParse(_limit.text) ?? 0;
    return SmartRules(
      liked: _liked,
      genres: _genres,
      yearFrom: int.tryParse(_yearFrom.text),
      yearTo: int.tryParse(_yearTo.text),
      added: _added,
      playsFrom: int.tryParse(_playsFrom.text),
      playsTo: int.tryParse(_playsTo.text),
      played: _played,
      sort: _sort,
      backward: _backward,
      limit: limit > 0 ? limit : null,
    );
  }

  void _set(VoidCallback change) {
    setState(change);
    _count();
  }

  /// Shows how many songs match, soon after the last change.
  void _count() {
    _wait?.cancel();
    _wait = Timer(const Duration(milliseconds: 200), () async {
      final ask = ++_asked;
      final n = (await core.fillSmart(rules: _rules, fresh: false)).length;
      if (mounted && ask == _asked) setState(() => _found = n);
    });
  }

  Future<void> _save() async {
    final name = _name.text.trim(), old = widget.of;
    if (name.isEmpty) return say('Give the playlist a name.');
    setState(() => _saving = true);
    final ok = await attempt(() => core.saveSmart(server: _server, id: old?.id, name: name, rules: _rules), done: old == null ? 'Smart playlist made' : null);
    if (ok && old != null) {
      store.smart = await core.smartPlaylists();
      unawaited(attempt(() => store.fillSmart(old.id, changed: true)));
    }
    if (!mounted) return;
    ok ? Navigator.pop(context) : setState(() => _saving = false);
  }

  Future<void> _pickGenres() async {
    final all = await core.genres();
    if (!mounted) return;
    final picked = await showDialog<List<String>>(context: context, builder: (_) => _GenrePicker(all, _genres));
    if (picked != null) _set(() => _genres = picked);
  }

  Widget _row(String label, Widget child) => Padding(
    padding: const EdgeInsets.symmetric(vertical: 6),
    child: Row(
      children: [
        SizedBox(width: 88, child: Text(label, style: const TextStyle(fontWeight: FontWeight.w600))),
        Expanded(child: child),
      ],
    ),
  );

  Widget _field(TextEditingController c, String hint, String label, {int digits = 6}) => Expanded(
    child: Semantics(
      label: label,
      child: TextField(
        controller: c,
        keyboardType: TextInputType.number,
        inputFormatters: [FilteringTextInputFormatter.digitsOnly, LengthLimitingTextInputFormatter(digits)],
        decoration: InputDecoration(hintText: hint, hintStyle: const TextStyle(color: C.dim), fillColor: C.artwork, contentPadding: const EdgeInsets.symmetric(horizontal: 8, vertical: 12), isDense: true),
      ),
    ),
  );

  /// As wide as the chosen text, with the arrow right behind it, like [SortButton].
  Widget _choose<T>(T value, Map<T, String> options, ValueChanged<T> set) => LayoutBuilder(
    builder: (context, box) => Align(
      alignment: Alignment.centerLeft,
      widthFactor: 1,
      heightFactor: 1,
      child: DropdownButtonHideUnderline(
        child: DropdownButton<T>(
          value: value,
          padding: const EdgeInsets.symmetric(horizontal: 12),
          borderRadius: BorderRadius.circular(8),
          menuWidth: 220,
          dropdownColor: C.menu,
          icon: const Icon(Icons.expand_more_rounded, size: 20, color: C.text),
          items: [for (final o in options.entries) DropdownMenuItem(value: o.key, child: Text(o.value, overflow: TextOverflow.ellipsis))],
          selectedItemBuilder: (_) => [
            for (final o in options.entries)
              o.key == value
                  ? ConstrainedBox(
                      constraints: BoxConstraints(maxWidth: box.maxWidth - 44),
                      child: Align(alignment: Alignment.centerLeft, widthFactor: 1, child: Text(o.value, maxLines: 1, overflow: TextOverflow.ellipsis)),
                    )
                  : const SizedBox.shrink(),
          ],
          onChanged: (v) => set(v as T),
        ),
      ),
    ),
  );

  Widget _age(SmartAge? a, String within, String longer, ValueChanged<SmartAge?> set) => Align(
    alignment: Alignment.centerLeft,
    child: Wrap(
      children: [
        _choose<bool?>(a?.longer, {null: 'Any time', false: within, true: longer}, (v) => _set(() => set(v == null ? null : SmartAge(days: a?.days ?? 90, longer: v)))),
        if (a != null) _choose(a.days, {..._periods, a.days: _period(a.days)}, (d) => _set(() => set(SmartAge(days: d, longer: a.longer)))),
      ],
    ),
  );

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.all(16),
    child: Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(widget.of == null ? 'New smart playlist' : 'Edit smart playlist', style: const TextStyle(fontSize: 20, fontWeight: FontWeight.w700)),
        const SizedBox(height: 4),
        const Text('It has the songs that match every rule, and fills itself again each time you open it.', style: TextStyle(color: C.dim, fontSize: 13)),
        const SizedBox(height: 12),
        Flexible(
          child: SingleChildScrollView(
            child: Column(
              children: [
                _row(
                  'Name',
                  Semantics(
                    label: 'Name',
                    child: TextField(controller: _name, autofocus: widget.of == null, decoration: const InputDecoration(fillColor: C.artwork, contentPadding: EdgeInsets.symmetric(horizontal: 8, vertical: 12), isDense: true)),
                  ),
                ),
                if (widget.of == null && _servers.length > 1) _row('Kept on', _choose(_server, {for (final s in _servers) s: store.serverName(s)}, (s) => setState(() => _server = s))),
                _row(
                  'Liked',
                  Wrap(
                    spacing: 8,
                    runSpacing: 8,
                    children: [for (final (v, name) in const [(null, 'Any'), (true, 'Liked'), (false, 'Not liked')]) IntrinsicWidth(child: FilterPill(name, on: _liked == v, onTap: () => _set(() => _liked = v)))],
                  ),
                ),
                _row(
                  'Genre',
                  Align(
                    alignment: Alignment.centerLeft,
                    child: TextButton(onPressed: _pickGenres, child: Text(_genres.isEmpty ? 'Any genre' : _genres.join(' or '), maxLines: 2, overflow: TextOverflow.ellipsis)),
                  ),
                ),
                _row('Year', Row(spacing: 12, children: [_field(_yearFrom, 'From', 'First year', digits: 4), _field(_yearTo, 'To', 'Last year', digits: 4)])),
                _row('Date added', _age(_added, 'In the last', 'Not in the last', (a) => _added = a)),
                _row('Plays', Row(spacing: 12, children: [_field(_playsFrom, 'At least', 'Fewest plays'), _field(_playsTo, 'At most', 'Most plays')])),
                _row('Last played', _age(_played, 'In the last', 'Not in the last', (a) => _played = a)),
                const Divider(color: C.raisedHover),
                _row('Order', Align(alignment: Alignment.centerLeft, child: SortButton(options: _sorts, value: _sort, backward: _backward, onChanged: (s, b) => _set(() {
                  _sort = s;
                  _backward = b;
                })))),
                _row('Most songs', Row(children: [_field(_limit, 'No limit', 'Most songs')])),
              ],
            ),
          ),
        ),
        const SizedBox(height: 12),
        Row(
          children: [
            Expanded(child: Text(_found == null ? '' : '${count(_found!, 'song')} now', style: const TextStyle(color: C.dim))),
            TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
            const SizedBox(width: 8),
            FilledButton(onPressed: _saving ? null : _save, child: const Text('Save')),
          ],
        ),
      ],
    ),
  );
}

class _GenrePicker extends StatefulWidget {
  const _GenrePicker(this.all, this.chosen);
  final List<String> all;
  final List<String> chosen;
  @override
  State<_GenrePicker> createState() => _GenrePickerState();
}

class _GenrePickerState extends State<_GenrePicker> {
  // Tags differ in capitals from server to server.
  late final _on = {for (final g in widget.chosen) g.toLowerCase(): g};
  String _text = '';

  @override
  Widget build(BuildContext context) {
    final names = {for (final g in widget.all) g.toLowerCase(): g};
    final shown = [for (final e in {...names, ..._on}.entries) if (e.key.contains(_text)) e];
    return AlertDialog(
      title: const Text('Any of these genres'),
      contentPadding: const EdgeInsets.symmetric(vertical: 16),
      content: SizedBox(
        width: 360,
        height: 400,
        child: Column(
          children: [
            Padding(padding: const EdgeInsets.symmetric(horizontal: 24), child: TextField(decoration: const InputDecoration(hintText: 'Search genres', isDense: true), onChanged: (v) => setState(() => _text = v.trim().toLowerCase()))),
            const SizedBox(height: 8),
            Expanded(
              child: Material(
                type: MaterialType.transparency,
                child: ListView.builder(
                  itemCount: shown.length,
                  itemBuilder: (_, i) => CheckboxListTile(
                    dense: true,
                    contentPadding: const EdgeInsets.symmetric(horizontal: 24),
                    title: Text(shown[i].value),
                    value: _on.containsKey(shown[i].key),
                    onChanged: (v) => setState(() => v! ? _on[shown[i].key] = shown[i].value : _on.remove(shown[i].key)),
                  ),
                ),
              ),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
        FilledButton(onPressed: () => Navigator.pop(context, _on.values.toList()), child: const Text('Done')),
      ],
    );
  }
}

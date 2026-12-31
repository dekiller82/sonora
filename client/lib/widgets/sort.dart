import 'package:material_ui/material_ui.dart';

import '../theme.dart';
import 'common.dart';

/// One way to order a list, with words for its two directions.
class SortOption<T> {
  const SortOption(this.value, this.name, this.forward, this.backward);
  const SortOption.text(this.value, this.name) : forward = 'A to Z', backward = 'Z to A';
  const SortOption.date(this.value, this.name) : forward = 'Newest first', backward = 'Oldest first';
  final T value;
  final String name;
  final String forward;
  final String backward;
}

/// Says how a list is ordered. A tap opens every choice: a sheet on phones, a menu on desktop.
class SortButton<T> extends StatelessWidget {
  const SortButton({super.key, this.title = 'Sort by', required this.options, required this.value, required this.backward, required this.onChanged});
  final String title;
  final List<SortOption<T>> options;
  final T value;
  final bool backward;
  final void Function(T value, bool backward) onChanged;

  SortOption<T> get _now => options.firstWhere((o) => o.value == value);

  @override
  Widget build(BuildContext context) {
    final way = backward ? _now.backward : _now.forward, only = options.length == 1;
    return Semantics(
      button: true,
      label: '$title: ${only ? way : '${_now.name}, $way'}',
      excludeSemantics: true,
      onTap: () => _choose(context),
      child: InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: () => _choose(context),
        child: ConstrainedBox(
          constraints: const BoxConstraints(minHeight: 48),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 8),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                const Icon(Icons.swap_vert_rounded, size: 20, color: C.text),
                const SizedBox(width: 6),
                Flexible(
                  child: Text.rich(
                    TextSpan(
                      text: only ? way : _now.name,
                      children: [if (!only) TextSpan(text: ' • $way', style: const TextStyle(color: C.dim, fontWeight: FontWeight.w400))],
                    ),
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(fontSize: 14, fontWeight: FontWeight.w600),
                  ),
                ),
                const Icon(Icons.expand_more_rounded, size: 20),
              ],
            ),
          ),
        ),
      ),
    );
  }

  /// A new order starts in its usual direction.
  List<(IconData?, String, bool, VoidCallback)> get _orders => [
    if (options.length > 1) for (final o in options) (null, o.name, o.value == value, () => onChanged(o.value, o.value == value && backward)),
  ];

  List<(IconData?, String, bool, VoidCallback)> get _ways => [
    (Icons.arrow_downward_rounded, _now.forward, !backward, () => onChanged(value, false)),
    (Icons.arrow_upward_rounded, _now.backward, backward, () => onChanged(value, true)),
  ];

  void _choose(BuildContext context) {
    if (isPhone(context)) {
      Widget heading(String text) => Padding(
        padding: const EdgeInsets.fromLTRB(16, 4, 16, 8),
        child: Text(text, style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w700)),
      );
      showModalBottomSheet<void>(
        context: context,
        isScrollControlled: true,
        useRootNavigator: true,
        useSafeArea: true,
        builder: (sheet) {
          Widget row((IconData?, String, bool, VoidCallback) r) => ListTile(
            selected: r.$3,
            selectedColor: C.accent,
            leading: r.$1 == null ? null : Icon(r.$1),
            title: Text(r.$2),
            trailing: r.$3 ? const Icon(Icons.check_rounded) : null,
            onTap: () {
              Navigator.pop(sheet);
              r.$4();
            },
          );
          return SafeArea(
            child: SingleChildScrollView(
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  heading(title),
                  ..._orders.map(row),
                  if (options.length > 1) ...[const Divider(color: C.raisedHover), heading('Order')],
                  ..._ways.map(row),
                ],
              ),
            ),
          );
        },
      );
      return;
    }
    final box = Overlay.of(context, rootOverlay: true).context.findRenderObject()! as RenderBox;
    final me = context.findRenderObject()! as RenderBox;
    PopupMenuItem<VoidCallback> item((IconData?, String, bool, VoidCallback) r) => PopupMenuItem(
      value: r.$4,
      height: 40,
      child: Row(
        children: [
          Expanded(child: Text(r.$2, style: r.$3 ? const TextStyle(color: C.accent) : null)),
          const SizedBox(width: 24),
          if (r.$3) const Icon(Icons.check_rounded, size: 18, color: C.accent) else const SizedBox(width: 18),
        ],
      ),
    );
    showMenu<VoidCallback>(
      context: context,
      useRootNavigator: true,
      position: RelativeRect.fromRect(me.localToGlobal(Offset(0, me.size.height)) & Size.zero, Offset.zero & box.size),
      items: [..._orders.map(item), if (options.length > 1) const PopupMenuDivider(), ..._ways.map(item)],
    ).then((run) => run?.call());
  }
}

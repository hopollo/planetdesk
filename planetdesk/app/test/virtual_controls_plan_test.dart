import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/features/session/virtual_controls_model.dart';

void main() {
  group('virtual control plans', () {
    test('encodePlan round-trips a layout with modes and macro timing', () {
      final layout = VirtualLayout(
        name: 'FPS',
        controls: [
          scrollControl(
            id: 'wheel',
            x: 0.5,
            y: 0.5,
            mode: ScrollMode.directional,
          ),
          macroControl(
            id: 'combo',
            sequence: 'Ctrl+C',
            x: 0.2,
            y: 0.2,
            delays: const [0, 120],
          ),
        ],
      );

      final json = VirtualLayoutsData.encodePlan(layout);
      expect(json, contains('planetdesk-vk-plan'));

      final decoded = VirtualLayoutsData.decodePlans(json);
      expect(decoded, isNotNull);
      expect(decoded!.single.name, 'FPS');
      final controls = decoded.single.controls;
      expect(controls.first.scrollMode, ScrollMode.directional);
      expect(controls.last.macroDelays, [0, 120]);
    });

    test('decodePlans accepts a bare layout and a full export', () {
      final layout = VirtualLayout(name: 'Bare', controls: const []);
      final bare = VirtualLayoutsData.decodePlans(
        '{"name":"Bare","controls":[]}',
      );
      expect(bare!.single.name, layout.name);

      final export = VirtualLayoutsData(
        activeName: 'Bare',
        layouts: [layout],
      ).encode();
      final fromExport = VirtualLayoutsData.decodePlans(export);
      expect(fromExport!.single.name, 'Bare');
    });

    test('decodePlans rejects junk', () {
      expect(VirtualLayoutsData.decodePlans('nope'), isNull);
      expect(VirtualLayoutsData.decodePlans('[]'), isNull);
      expect(VirtualLayoutsData.decodePlans('{"nope":1}'), isNull);
    });

    test('scroll labels follow the mode', () {
      expect(scrollModeLabel(ScrollMode.vertical), 'Vertical');
      expect(scrollModeLabel(ScrollMode.oneWay), 'Un axe');
      expect(
        scrollControl(id: 'a', x: 0, y: 0, mode: ScrollMode.directional).label,
        'Scroll Directionnel',
      );
    });
  });

  group('macro recorder', () {
    test('records modifier chords with gaps between steps', () {
      var now = DateTime(2026, 1, 1, 12);
      final recorder = MacroRecorder(clock: () => now);

      recorder.key('Control', true);
      recorder.key('c', true);
      recorder.key('c', false);
      recorder.key('Control', false);

      now = now.add(const Duration(milliseconds: 250));
      recorder.key('Return', true);
      recorder.key('Return', false);

      expect(recorder.steps, [
        ['Ctrl', 'C'],
        ['Enter'],
      ]);
      expect(recorder.delays, [0, 250]);
      expect(recorder.sequence, 'Ctrl+C, Enter');
    });

    test('ignores auto-repeat and clamps long gaps', () {
      var now = DateTime(2026, 1, 1, 12);
      final recorder = MacroRecorder(clock: () => now);

      recorder.key('A', true);
      recorder.key('A', true);
      now = now.add(const Duration(minutes: 10));
      recorder.key('B', true);

      expect(recorder.steps, [
        ['A'],
        ['B'],
      ]);
      expect(recorder.delays.last, 5000);

      recorder.clear();
      expect(recorder.isEmpty, isTrue);
      expect(recorder.sequence, isEmpty);
    });

    test('canonicalKeyLabel normalises aliases and single letters', () {
      expect(canonicalKeyLabel('Control'), 'Ctrl');
      expect(canonicalKeyLabel('Meta'), 'Win');
      expect(canonicalKeyLabel('Escape'), 'Esc');
      expect(canonicalKeyLabel('a'), 'A');
      expect(canonicalKeyLabel('Space'), 'Space');
    });
  });
}

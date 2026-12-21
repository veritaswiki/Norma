import hashlib
import json
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from collections import defaultdict
from pathlib import Path


SHA256 = {
    'ne_10m_admin_0_countries.geojson': '239eec57ac17f100a11e2536cffc56752c318b50ae765b0918ff7aab4ce8f255',
    'ne_10m_populated_places.geojson': '9b8e3de09048ef00dfc70357dbb9fa324493f214b5e0ae4daf1aa79a8d10116b',
    'endpoints.json': 'e30cfe174f7c816e7d87508862ed5c09328b83af31f3c830b395dd2e6aa991b1',
    'emoji-test.txt': '1d8a944f88d7952f7ef7c5167fef3c67995bcae24543949710231b03a201acda',
    'en.xml': '8511aadd046fdba2f0ffe590266ced8bbf48175ad139b2675d85d7141057b235',
    'zh.xml': '92389f71659998736530c72d4dcc86e453fe0be170cde5c5ad27094cab2a2de8',
    'languages.yml': '9be11707a14db348cc379ce68e726c1527e7a051fbbc4bad2e2b300b03a6ae92',
    'popular.yml': 'e81d08d0afcb774124fb0b4c8a0480e92e826fd6ede3534e94ff16c7b18be8b3',
}


def read(directory, name):
    raw = (directory / name).read_bytes()
    if hashlib.sha256(raw).hexdigest() != SHA256[name]:
        raise ValueError(f'Unexpected SHA-256: {name}')
    return raw.decode('utf-8')


def key(text):
    return re.sub(r'[^\w]+', ' ', (text or '').lower()).strip()


def geography(data):
    countries = {}
    edges = {}
    translations = defaultdict(set)
    for feature in json.loads(data['ne_10m_admin_0_countries.geojson'])['features']:
        p = feature['properties']
        continent = key(p['CONTINENT'])
        if p['UN_A3'] == '-099' and p['ISO_A2'] == '-99':
            continue
        if continent not in {'africa', 'asia', 'europe', 'north america', 'south america', 'oceania'}:
            continue
        name = min(map(key, (p['NAME_LONG'], p['ADMIN'])), key=len)
        countries[p['ADM0_A3']] = name
        translations[key(p['NAME_ZH'])].add(name)
        for label in {name, key(p['NAME_ZH'])} - {''}:
            edges[label] = ('Continent', continent)

    places = [f['properties'] for f in json.loads(data['ne_10m_populated_places.geojson'])['features']]
    regions = {}
    for p in places:
        code, region = p['ADM0_A3'], key(p['ADM1NAME'])
        if code not in {'USA', 'CAN', 'AUS', 'CHN'} or not region:
            continue
        if region in countries.values():
            region += ' state'
        regions[code, key(p['ADM1NAME'])] = region
        edges[region] = ('Country', countries[code])

    cities = [p for p in places if p['ADM0_A3'] in countries and (p['ADM0CAP'] or p['POP_MAX'] >= 1_000_000)]
    districts = defaultdict(set)
    for p in cities:
        districts[p['ADM0_A3'], key(p['NAMEASCII'])].add(p['ADM1NAME'])
    for p in sorted(cities, key=lambda x: (-x['POP_MAX'], x['NE_ID'])):
        code = p['ADM0_A3']
        name = key(p['NAMEASCII'])
        zh = key(p['NAME_ZH'])
        region = regions.get((code, key(p['ADM1NAME'])))
        ambiguous = len(districts[code, name]) > 1
        if region == name:
            if code == 'USA':
                name += ' city'
            else:
                region = None
        country = ('Country', countries[code])
        parent = ('AdminRegion', region) if region else country
        edges.setdefault(name, country if ambiguous else parent)
        edges.setdefault(zh, parent)
        if p['ADM0CAP'] and edges[name] == edges[zh] == parent:
            translations[zh].add(name)
        if name.endswith(' d c'):
            edges[name[:-3] + 'dc'] = parent

    aws = next(x for x in json.loads(data['endpoints.json'])['partitions'] if x['partition'] == 'aws')
    for code, entry in aws['regions'].items():
        area, location = entry['description'][:-1].split(' (')
        place = key(location.removeprefix('N. '))
        if place == 'central':
            place = key(area)
        place = {'uae': countries['ARE'], 'tel aviv': 'tel aviv yafo'}.get(place, place)
        if place in countries.values():
            level = 'Country'
        elif place in regions.values():
            level = 'AdminRegion'
        elif place in edges:
            level = 'City'
        else:
            raise ValueError(f'Unresolved region: {code}')
        edges[code] = (level, place)
    return edges, translations


def programming_languages(data):
    result = set()
    for name in re.findall(r'^- (.+)$', data['popular.yml'], re.M):
        block = re.search(r'^' + re.escape(name) + r':\n((?: [^\n]*\n)+)', data['languages.yml'], re.M)[1]
        if '  type: programming\n' in block and len(name) >= 3 and name.isalpha():
            result.add(name.lower())
    return result


def vocabulary(data, translations):
    groups = {
        'animal-amphibian': 'amphibian', 'animal-bird': 'bird', 'animal-mammal': 'mammal',
        'animal-reptile': 'reptile', 'clothing': 'clothing', 'food-fruit': 'fruit',
        'food-sweet': 'dessert', 'food-vegetable': 'vegetable', 'musical-instrument': 'instrument',
        'plant-flower': 'flower', 'sport': 'sport', 'transport-water': 'watercraft',
    }
    exclude = set('anchor avocado backpack bird bouquet chestnut crown dragon feather glasses goggles '
                  'handbag lipstick peanuts purse ring rosette skis sled sunglasses unicorn wing'.split())
    labels = {}
    for locale in ['en', 'zh']:
        annotations = ET.fromstring(data[f'{locale}.xml']).iter('annotation')
        labels[locale] = {x.get('cp'): x.text for x in annotations if x.get('type') == 'tts'}
    categories = defaultdict(set)
    for line in data['emoji-test.txt'].splitlines():
        if line.startswith('# subgroup: '):
            group = line.split()[-1]
        elif '; fully-qualified' in line and group in groups:
            cp = line.split('# ')[1].split()[0].replace('\ufe0f', '')
            name = labels['en'].get(cp, '')
            if not re.fullmatch('[a-z]{3,}', name) or name in exclude:
                continue
            categories[groups[group]].add(name)
            zh = labels['zh'].get(cp, '')
            if re.fullmatch('[一-鿿]+', zh):
                translations[zh].add(name)
    bilingual = defaultdict(set)
    for zh, names in translations.items():
        if len(names) == 1 and re.fullmatch('[一-鿿]+', zh):
            bilingual[next(iter(names))].add(zh)
    for annotation in ET.fromstring(data['en.xml']).iter('annotation'):
        if annotation.get('cp') in {'🍗', '🥩', '🥓'} and not annotation.get('type'):
            categories['meat'].update(annotation.text.split(' | '))
    categories['meat'].difference_update('bone breakfast chop cut food hungry leg meat poultry red'.split())
    return categories, bilingual


def quote(s):
    return json.dumps(s, ensure_ascii=False)


def geo_source(edges):
    grouped = defaultdict(list)
    for name, parent in edges.items():
        grouped[parent].append(name)
        seen = set()
        while name in edges:
            if name in seen or len(seen) == 4:
                raise ValueError('Invalid hierarchy')
            seen.add(name)
            name = edges[name][1]
    lines = ['''// SPDX-FileComment: Modified Botocore region descriptions; see THIRD_PARTY.md
use super::HierarchyLevel;

macro_rules! parents {
    ($($level:ident $parent:literal => [$($name:literal),+];)+) => {
        &[$($(($name, $parent, HierarchyLevel::$level),)+)+]
    };
}

pub const GEO_HIERARCHY_EDGES: &[(&str, &str, HierarchyLevel)] = parents! {''']
    for (level, parent), members in sorted(grouped.items()):
        names = sorted(members)
        for i in range(0, len(names), 6):
            terms = ', '.join(map(quote, names[i:i + 6]))
            lines.append(f'    {level} {quote(parent)} => [{terms}];')
    return '\n'.join(lines + ['};', ''])


def rows(name, mapping):
    lines = [f'pub(super) const {name}: &[(&str, &str)] = &[']
    for head, terms in sorted(mapping.items()):
        members = ' '.join(sorted(terms))
        lines.append(f'    ({quote(head)}, {quote(members)}),')
    return '\n'.join(lines + ['];', ''])


def main(directory):
    data = {name: read(directory, name) for name in SHA256}
    edges, translations = geography(data)
    categories, bilingual = vocabulary(data, translations)
    for parent, names in {**categories, 'programming language': programming_languages(data)}.items():
        for name in names:
            edges.setdefault(name, ('Category', parent))
    outputs = {
        'norma-core/src/geo_hierarchy_table.rs': geo_source(edges),
        'norma-lexicon-gen/src/vocabulary.rs': rows('TRANSLATIONS', bilingual) + '\n' + rows('CATEGORIES', categories),
    }
    for name, source in outputs.items():
        formatted = subprocess.run(['rustfmt', '--edition', '2024'], input=source.encode(),
                                   stdout=subprocess.PIPE, check=True)
        (Path(__file__).resolve().parents[1] / 'crates' / name).write_bytes(formatted.stdout)


if __name__ == '__main__':
    main(Path(sys.argv[1]))

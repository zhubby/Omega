"""Check the generated mdBook navigation, edit links and local references offline."""

import argparse
from html.parser import HTMLParser
import os
from pathlib import Path
import tomllib
from urllib.parse import unquote, urlsplit


class Page(HTMLParser):
    def __init__(self, path):
        super().__init__()
        self.ids = set()
        self.links = set()
        self.edit = None
        self.feed(path.read_text(encoding='utf-8'))
        self.close()

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if 'id' in attrs:
            self.ids.add(attrs['id'])
        if tag == 'a' and attrs.get('rel') == 'edit':
            self.edit = attrs.get('href')
        if tag != 'base':
            self.links.update(attrs[key] for key in ('href', 'src') if attrs.get(key))


def check_book(source, output, html):
    pages = {path: Page(path) for path in output.rglob('*.html')}
    toc = pages.get(output / 'toc.html')
    if not toc:
        yield 'Missing mdBook table of contents (toc.html)'
        return

    for chapter in sorted(source.rglob('*.md')):
        if chapter == source / 'SUMMARY.md':
            continue
        name = chapter.relative_to(source).with_suffix('.html')
        if chapter.stem.lower() == 'readme':
            name = name.with_name('index.html')
        if name.as_posix() not in toc.links or output / name not in pages:
            yield f'{chapter} is missing from the book. Check {source}/SUMMARY.md'
            continue
        expected = f"{html['git-repository-url']}/edit/main/{chapter.as_posix()}"
        if pages[output / name].edit != expected:
            yield f'{name} should link to {expected} for edits'

    for path, page in pages.items():
        for link in page.links:
            url = urlsplit(link)
            if url.scheme or url.netloc:
                continue
            target = (path.parent / unquote(url.path)).resolve() if url.path else path
            if target.is_dir():
                target /= 'index.html'
            if not target.is_relative_to(output) or not target.is_file():
                yield f'{path.relative_to(output)} has a broken link to {link}'
            elif url.fragment and target in pages and unquote(url.fragment) not in pages[target].ids:
                yield f'{path.relative_to(output)} has a missing anchor in {link}'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('dir', nargs='?', default='.')
    parser.add_argument('-d', '--dest-dir')
    parser.add_argument('-o', '--open', action='store_true')
    args = parser.parse_args()
    os.chdir(args.dir)
    config = tomllib.loads(Path('book.toml').read_text())
    source = Path(config['book']['src'])
    output = Path(args.dest_dir or os.getenv('MDBOOK_BUILD__BUILD_DIR') or config['build']['build-dir'])
    errors = sorted(check_book(source, output.resolve(), config['output']['html']))
    if errors:
        raise SystemExit('\n'.join(errors))
    print(f'Checked mdBook navigation and links in {output}')


if __name__ == '__main__':
    main()

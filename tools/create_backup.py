import os
import zipfile
import datetime
import shutil
import time

timestamp = datetime.datetime.now().strftime('%Y-%m-%d_%H%M')
user_profile = os.environ.get('USERPROFILE') or os.path.expanduser('~')
base_dir = os.path.join(user_profile, 'RustroverProjects')
source_dir = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
primary_zip = os.path.join(base_dir, f'winzen-rust_backup_{timestamp}.zip')
secondary_zip = os.path.join(base_dir, 'Rust', f'winzen-rust_backup_{timestamp}.zip')

# Exclude heavy build artifacts, temporary caches, and redundant files
EXCLUDE_DIRS = {
    'target',
    'target-tools',
    'node_modules',
    'dist',
    'dist-ssr',
    '.idea',
    '.vscode',
    '__pycache__',
    '.pytest_cache',
}
EXCLUDE_EXTS = {'.log', '.tmp', '.zip'}
EXCLUDE_FILES = {'build_err.txt'}

def to_long_path(p):
    p = os.path.abspath(p)
    if not p.startswith("\\\\?\\"):
        return "\\\\?\\" + p
    return p

print("==========================================")
print(f"WinZen Master Backup Engine")
print(f"Timestamp: {timestamp}")
print(f"Source: {source_dir}")
print(f"Primary Archive: {primary_zip}")
print("==========================================")

os.makedirs(base_dir, exist_ok=True)
os.makedirs(os.path.join(base_dir, 'Rust'), exist_ok=True)

src_long = to_long_path(source_dir)
t0 = time.time()
file_count = 0
has_git = False
has_graphify = False

with zipfile.ZipFile(primary_zip, 'w', compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
    for root, dirs, files in os.walk(src_long):
        # In-place directory pruning
        dirs[:] = [d for d in dirs if d.lower() not in EXCLUDE_DIRS]

        for file in files:
            ext = os.path.splitext(file)[1].lower()
            if ext in EXCLUDE_EXTS or file in EXCLUDE_FILES:
                continue
            full_path = os.path.join(root, file)
            rel_path = os.path.relpath(full_path, src_long).replace('\\', '/')

            if rel_path.startswith('.git'):
                has_git = True
            if 'graphify-out' in rel_path:
                has_graphify = True

            zf.write(full_path, arcname=rel_path)
            file_count += 1

elapsed = time.time() - t0
size_mb = os.path.getsize(primary_zip) / (1024 * 1024)
print(f"\n[+] Packed {file_count} files in {elapsed:.1f}s.")
print(f"[+] Archive size: {size_mb:.2f} MB")
print(f"    - Includes full .git: {has_git}")
print(f"    - Includes graphify-out: {has_graphify}")

# Verify integrity
print("\n[*] Testing archive integrity...")
with zipfile.ZipFile(primary_zip, 'r') as zf:
    bad_file = zf.testzip()
    if bad_file:
        raise RuntimeError(f"Integrity check failed: corrupted file {bad_file}")
    print("[+] Integrity test: 100% PASSED (zero corruption)")

# Mirror to secondary backup folder (Rust/)
shutil.copy2(primary_zip, secondary_zip)
print(f"[+] Mirrored to: {secondary_zip}")
print("\n==========================================")
print("WINZEN BACKUP SUCCESSFULLY CREATED!")
print("==========================================")

using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Threading.Tasks;

internal sealed class ParallelVulkanWarm
{
    private const int WorkerSize = 25;
    internal const int BatchSize = 16 * WorkerSize;
    private readonly string catalog;
    private readonly string cacheFile;
    private readonly string fingerprint;
    private readonly bool usedOnly;
    private readonly List<Pipeline> pipelines;
    private readonly HashSet<string> done;
    private readonly HashSet<string> bad;

    internal ParallelVulkanWarm(string catalog, string cacheFile, string fingerprint, bool usedOnly)
    {
        this.catalog = catalog;
        this.cacheFile = cacheFile;
        this.fingerprint = fingerprint;
        this.usedOnly = usedOnly;
        string prefix = fingerprint + " ";
        done = new HashSet<string>(Lines("warm-done.txt").Where(line => line.StartsWith(prefix, StringComparison.Ordinal))
            .Select(line => line.Substring(prefix.Length)));
        bad = new HashSet<string>(Lines("warm-bad.txt").Select(line => line.Split(' ')[0]));
        var early = new HashSet<string>(Lines("early-pipelines.txt"));
        var costs = new Dictionary<string, long>(StringComparer.Ordinal);
        foreach (var row in Lines("slow-pipelines.txt")) {
            var parts = row.Split(' ');
            long ms;
            if (parts.Length == 2 && early.Contains(parts[0]) &&
                Int64.TryParse(parts[1], NumberStyles.None, CultureInfo.InvariantCulture, out ms)) {
                long previous;
                costs.TryGetValue(parts[0], out previous);
                costs[parts[0]] = Math.Max(ms, previous);
            }
        }
        pipelines = new List<Pipeline>();
        using (var reader = new BinaryReader(File.OpenRead(Path.Combine(catalog, "known-pipelines.bin")))) {
            var file = reader.BaseStream;
            while (file.Position < file.Length) {
                uint size = reader.ReadUInt32();
                if (size < 18 || size > file.Length - file.Position)
                    throw new InvalidDataException("Record incompleto nel catalogo pipeline.");
                long end = file.Position + size;
                string key = BitConverter.ToString(reader.ReadBytes(16)).Replace("-", "").ToLowerInvariant();
                int shaderBytes = reader.ReadByte() * 33;
                if (shaderBytes >= end - file.Position)
                    throw new InvalidDataException("Elenco shader incompleto nel catalogo pipeline.");
                string family = Convert.ToBase64String(reader.ReadBytes(shaderBytes));
                file.Position = end;
                pipelines.Add(new Pipeline { Id = pipelines.Count, Key = key, Family = family });
            }
        }
        pipelines = pipelines.Where(pipeline => !usedOnly || early.Contains(pipeline.Key))
            .OrderBy(pipeline => !early.Contains(pipeline.Key))
            .ThenByDescending(pipeline => costs.ContainsKey(pipeline.Key) ? costs[pipeline.Key] : 0)
            .ThenBy(pipeline => pipeline.Key, StringComparer.Ordinal).ToList();
        if (!usedOnly) {
            var later = pipelines.Where(pipeline => !early.Contains(pipeline.Key))
                .GroupBy(pipeline => pipeline.Family).SelectMany(family => family);
            pipelines = pipelines.Where(pipeline => early.Contains(pipeline.Key)).Concat(later).ToList();
        }
    }

    private IEnumerable<string> Lines(string name)
    {
        string path = Path.Combine(catalog, name);
        return File.Exists(path) ? File.ReadLines(path) : Enumerable.Empty<string>();
    }

    internal async Task<bool> RunBatch(string folder, Func<int[], string, Task<Worker>> execute, Action<string> log)
    {
        var pending = pipelines.Where(pipeline => !done.Contains(pipeline.Key) && !bad.Contains(pipeline.Key))
            .Take(BatchSize).ToArray();
        if (pending.Length == 0) {
            log("Catalogo esaurito.");
            return false;
        }
        var jobs = new List<Task<Worker>>();
        foreach (var group in AssignWorkers(pending)) {
            string shard = Path.Combine(folder, "processo-" + (jobs.Count + 1).ToString("D2", CultureInfo.InvariantCulture));
            Directory.CreateDirectory(shard);
            jobs.Add(execute(group.Select(pipeline => pipeline.Id).ToArray(), shard));
        }
        log(pending.Length + " pipeline, " + jobs.Count + " processi con cache isolate.");
        if (!usedOnly) log(pending.Select(pipeline => pipeline.Family).Distinct().Count() + " combinazioni shader nel lotto.");
        var workers = await Task.WhenAll(jobs);
        foreach (var worker in workers)
            log(Path.GetFileName(worker.Folder) + ": " + worker.Completed.Count + " risposte, codice " + worker.ExitCode);

        var keys = pending.ToDictionary(pipeline => pipeline.Id, pipeline => pipeline.Key);
        var finished = workers.SelectMany(worker => worker.Completed.Keys).Select(id => keys[id]).Distinct().ToArray();
        var failures = workers.Where(worker => worker.Failed.HasValue).ToArray();
        if (finished.Length == 0 && failures.Length == 0)
            throw new InvalidOperationException("Nessuna pipeline elaborata nel lotto parallelo.");

        int added = await Task.Run(() => MergeCaches(cacheFile, workers, log));
        File.AppendAllLines(Path.Combine(catalog, "warm-done.txt"), finished.Select(key => fingerprint + " " + key));
        File.AppendAllLines(Path.Combine(catalog, "warm-bad.txt"),
            failures.Select(worker => keys[worker.Failed.Value] + " exit=" + worker.ExitCode));
        done.UnionWith(finished);
        bad.UnionWith(failures.Select(worker => keys[worker.Failed.Value]));
        log(finished.Length + " tentativi nel journal, " + added + " nuove voci Vulkan, " + failures.Length + " interruzioni.");
        return pipelines.Any(pipeline => !done.Contains(pipeline.Key) && !bad.Contains(pipeline.Key));
    }

    private IEnumerable<Pipeline[]> AssignWorkers(Pipeline[] pending)
    {
        int workerCount = (pending.Length + WorkerSize - 1) / WorkerSize;
        if (usedOnly)
            return Enumerable.Range(0, workerCount).Select(i => pending.Skip(i * WorkerSize).Take(WorkerSize).ToArray());

        var workers = Enumerable.Range(0, workerCount).Select(_ => new List<Pipeline>()).ToArray();
        foreach (var family in pending.GroupBy(pipeline => pipeline.Family).OrderByDescending(group => group.Count())) {
            var programs = new Queue<Pipeline>(family);
            foreach (var worker in workers.OrderBy(worker => worker.Count)) {
                while (worker.Count < WorkerSize && programs.Count > 0) worker.Add(programs.Dequeue());
                if (programs.Count == 0) break;
            }
        }
        return workers.Select(worker => worker.ToArray());
    }

    private sealed class Pipeline
    {
        internal int Id;
        internal string Key;
        internal string Family;
    }

    internal sealed class Worker
    {
        internal string Folder;
        internal int ExitCode;
        internal int? Failed;
        internal readonly Dictionary<int, bool> Completed = new Dictionary<int, bool>();
    }

    // VKD3D-Proton stream archive VKS4. Keep complete, checksummed records
    // and require the device, build and shader interface headers to match.
    private static int MergeCaches(string path, Worker[] workers, Action<string> log)
    {
        string temporary = path + ".arclab-" + Guid.NewGuid().ToString("N");
        var entries = new HashSet<Tuple<ulong, uint>>();
        byte[] header = null;
        int added = 0;
        try {
            using (var output = new BinaryWriter(new FileStream(temporary, FileMode.CreateNew))) {
                foreach (string source in new[] { path, path + ".write" })
                    CopyEntries(source, output, ref header, entries, log);
                foreach (var worker in workers) {
                    var streams = Directory.EnumerateFiles(worker.Folder, "vkd3d-proton*.cache*")
                        .Where(file => file.EndsWith(".cache", StringComparison.Ordinal) ||
                            file.EndsWith(".cache.write", StringComparison.Ordinal)).ToArray();
                    int saved = 0;
                    foreach (string source in streams) {
                        int before = entries.Count;
                        saved += CopyEntries(source, output, ref header, entries, log);
                        added += entries.Count - before;
                    }
                    if (saved == 0 && worker.Completed.Values.Any(valid => valid))
                        throw new InvalidDataException(Path.GetFileName(worker.Folder) + ": cache di compilazione assente.");
                }
                output.Flush();
                ((FileStream)output.BaseStream).Flush(true);
            }
            if (added == 0) return 0;
            if (File.Exists(path)) File.Replace(temporary, path, null);
            else File.Move(temporary, path);
            return added;
        } finally {
            if (File.Exists(temporary)) File.Delete(temporary);
        }
    }

    private static int CopyEntries(string path, BinaryWriter output, ref byte[] header,
        HashSet<Tuple<ulong, uint>> entries, Action<string> log)
    {
        if (!File.Exists(path) || new FileInfo(path).Length == 0) return 0;
        using (var reader = new BinaryReader(File.OpenRead(path))) {
            byte[] current = reader.ReadBytes(48);
            if (current.Length != 48 || current[0] != 'V' || current[1] != 'K' || current[2] != 'S' || current[3] != 4 ||
                (header != null && !header.SequenceEqual(current)))
                throw new InvalidDataException("Intestazione cache Vulkan incompatibile: " + path);
            if (header == null) {
                header = current;
                output.Write(header);
            }
            int count = 0;
            var stream = reader.BaseStream;
            while (stream.Length - stream.Position >= 24) {
                ulong hash = reader.ReadUInt64();
                ulong checksum = reader.ReadUInt64();
                uint length = reader.ReadUInt32();
                uint kind = reader.ReadUInt32();
                long padded = ((long)length + 7) & ~7L;
                if (padded > stream.Length - stream.Position || padded > Int32.MaxValue) {
                    log("Record incompleto della cache scartato: " + path);
                    return count;
                }
                byte[] blob = reader.ReadBytes((int)padded);
                if (kind > 2 || Checksum(blob, (int)length, hash, length, kind) != checksum)
                    throw new InvalidDataException("Checksum cache Vulkan non valido: " + path);
                count++;
                if (!entries.Add(Tuple.Create(hash, kind))) continue;
                output.Write(hash);
                output.Write(checksum);
                output.Write(length);
                output.Write(kind);
                output.Write(blob);
            }
            if (stream.Position != stream.Length)
                log("Coda incompleta della cache scartata: " + path);
            return count;
        }
    }

    private static ulong Checksum(byte[] bytes, int count, ulong hash, uint length, uint kind)
    {
        const ulong prime = 1099511628211;
        unchecked {
            ulong state = 14695981039346656037;
            for (int i = 0; i < count; i++) state = (state * prime) ^ bytes[i];
            state = (state * prime) ^ (uint)hash;
            state = (state * prime) ^ (uint)(hash >> 32);
            state = (state * prime) ^ length;
            return (state * prime) ^ kind;
        }
    }
}

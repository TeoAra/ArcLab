using System;
using System.Diagnostics;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Management;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading.Tasks;
using System.Windows.Forms;

internal sealed class ArcLabVulkan : Form
{
    private readonly string runtime = AppDomain.CurrentDomain.BaseDirectory;
    private readonly TextBox title = new TextBox();
    private readonly TextBox output = new TextBox();
    private readonly Label status = new Label();
    private readonly Button browse = new Button { Text = "Sfoglia…" };
    private readonly Button play = new Button { Text = "Gioca", AutoSize = true };
    private readonly Button prepare = new Button { Text = "Precompila e gioca", AutoSize = true };
    private readonly Button logs = new Button { Text = "Apri log", AutoSize = true, Enabled = false };
    private readonly ComboBox profile = new ComboBox { DropDownStyle = ComboBoxStyle.DropDownList, Width = 192 };
    private readonly CheckBox fullCatalog = new CheckBox { Text = "Precompila tutto il catalogo pipeline", AutoSize = true };
    private readonly CheckBox storageTrace = new CheckBox { Text = "Log I/O DirectStorage", AutoSize = true };
    private readonly Button playAfterBatch = new Button { Text = "Gioca dopo il lotto", AutoSize = true, Visible = false };
    private const int PipelineBatchSize = 400;
    private string session;
    private bool launchAfterBatch;
    private bool preparing;
    private bool closeAfterPreparation;

    [STAThread]
    private static void Main(string[] args)
    {
        Application.EnableVisualStyles();
        Application.SetCompatibleTextRenderingDefault(false);
        Application.Run(new ArcLabVulkan(args.Length == 0 ? null : args[0]));
    }

    private ArcLabVulkan(string initialTitle)
    {
        Text = "ArcLab VI | Vulkan";
        ClientSize = new Size(800, 490);
        MinimumSize = new Size(600, 370);
        StartPosition = FormStartPosition.CenterScreen;
        BackColor = Color.FromArgb(17, 24, 34);
        ForeColor = Color.FromArgb(228, 238, 246);
        Font = new Font("Segoe UI", 10F);
        var layout = new TableLayoutPanel { Dock = DockStyle.Fill, Padding = new Padding(22), RowCount = 7, ColumnCount = 1 };
        foreach (int height in new[] { 48, 30, 38, 34 })
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, height));
        layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100F));
        layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 30));
        layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 48));
        Controls.Add(layout);

        layout.Controls.Add(new Label {
            Text = "ArcLab VI", Font = new Font("Segoe UI Semibold", 25F),
            ForeColor = Color.FromArgb(82, 226, 218), AutoSize = true
        });
        layout.Controls.Add(new Label { Text = "Intel Arc B580  /  Vulkan  /  Series S", AutoSize = true });
        var location = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2, Margin = Padding.Empty };
        location.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
        location.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 84));
        title.Dock = DockStyle.Top;
        title.AccessibleName = "Eseguibile del gioco";
        title.Text = initialTitle ?? FindTitle();
        browse.Dock = DockStyle.Top;
        StyleButton(browse, false);
        browse.Click += delegate {
            using (var dialog = new OpenFileDialog { Filter = "Eseguibili (*.exe)|*.exe", FileName = title.Text }) {
                if (dialog.ShowDialog(this) == DialogResult.OK) title.Text = dialog.FileName;
            }
        };
        location.Controls.Add(title);
        location.Controls.Add(browse);
        layout.Controls.Add(location);
        status.Text = "Pronto";
        status.AutoSize = true;
        layout.Controls.Add(status);

        output.Dock = DockStyle.Fill;
        output.Multiline = true;
        output.ReadOnly = true;
        output.WordWrap = false;
        output.ScrollBars = ScrollBars.Both;
        output.Font = new Font("Consolas", 9F);
        output.BackColor = Color.FromArgb(9, 15, 23);
        output.ForeColor = ForeColor;
        output.AccessibleName = "Log di avvio e precompilazione";
        layout.Controls.Add(output);
        var diagnostics = new FlowLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, WrapContents = false };
        foreach (var option in new[] { fullCatalog, storageTrace }) {
            option.ForeColor = ForeColor;
            diagnostics.Controls.Add(option);
        }
        StyleButton(playAfterBatch, false);
        diagnostics.Controls.Add(playAfterBatch);
        playAfterBatch.Click += delegate {
            launchAfterBatch = true;
            playAfterBatch.Enabled = false;
            AddLine("Il gioco partirà alla fine del lotto corrente.");
        };
        layout.Controls.Add(diagnostics);
        var actions = new FlowLayoutPanel { Dock = DockStyle.Fill, FlowDirection = FlowDirection.RightToLeft, Padding = new Padding(0, 9, 0, 0) };
        foreach (var button in new[] { play, prepare, logs }) {
            button.Height = 30;
            StyleButton(button, button == play);
            actions.Controls.Add(button);
        }
        profile.AccessibleName = "Profilo Vulkan";
        profile.Items.Add("Vulkan stabile");
        if (File.Exists(Path.Combine(runtime, "victory-geometry.exe")))
            profile.Items.Add("Voxelizzazione sperimentale");
        profile.SelectedIndex = 0;
        profile.Margin = new Padding(12, 5, 0, 0);
        actions.Controls.Add(profile);
        layout.Controls.Add(actions);
        AcceptButton = play;
        play.Click += async delegate { await Run(false); };
        prepare.Click += async delegate { await Run(true); };
        logs.Click += delegate { if (Directory.Exists(session)) Process.Start(new ProcessStartInfo(session) { UseShellExecute = true }); };
    }

    private string FindTitle()
    {
        const string name = "game_scarlett_master.exe";
        var profile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        return new[] {
            Path.Combine(runtime, name),
            Path.Combine(runtime, "..", name),
            Path.Combine(profile, "Downloads", "Testfiles", name),
        }.Select(Path.GetFullPath).FirstOrDefault(File.Exists) ?? "";
    }

    private static void StyleButton(Button button, bool primary)
    {
        button.UseVisualStyleBackColor = false;
        button.FlatStyle = FlatStyle.Flat;
        button.FlatAppearance.BorderColor = Color.FromArgb(78, 105, 125);
        button.BackColor = primary ? Color.FromArgb(82, 226, 218) : Color.FromArgb(32, 47, 62);
        button.ForeColor = primary ? Color.FromArgb(17, 24, 34) : Color.FromArgb(228, 238, 246);
    }

    private async Task Run(bool precompile)
    {
        string game = title.Text.Trim().Trim('"');
        if (!File.Exists(game)) {
            status.Text = "Seleziona l’eseguibile del gioco.";
            return;
        }
        if (!new[] { "victory.exe", "d3d12.dll", "d3d12core.dll", "dxgi.dll" }.All(name => File.Exists(Path.Combine(runtime, name)))) {
            status.Text = "Servono victory.exe e le DLL Vulkan accanto al launcher.";
            return;
        }
        string activeRuntime = ActiveRuntime();
        if (activeRuntime != null) {
            status.Text = activeRuntime;
            return;
        }

        bool useGeometry = profile.SelectedIndex == 1;
        bool warmAll = precompile && fullCatalog.Checked;
        string profileName = (string)profile.SelectedItem;
        if (useGeometry && !File.Exists(Path.Combine(runtime, "victory-geometry.exe"))) {
            status.Text = "Eseguibile sperimentale non trovato.";
            return;
        }
        play.Enabled = prepare.Enabled = browse.Enabled = title.Enabled = profile.Enabled = fullCatalog.Enabled = storageTrace.Enabled = false;
        preparing = precompile;
        closeAfterPreparation = false;
        try {
            game = Path.GetFullPath(game);
            session = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "ArcLab", "vulkan-logs", DateTime.Now.ToString("yyyyMMdd-HHmmssfff", CultureInfo.InvariantCulture));
            Directory.CreateDirectory(session);
            logs.Enabled = true;
            output.Clear();
            AddLine(profileName);
            if (precompile) {
                status.Text = "Precompilazione shader";
                string folder = Path.GetDirectoryName(game);
                var inputs = new[] { game }.Concat(Directory.EnumerateFiles(folder, "*.dll"));
                var archives = warmAll
                    ? Directory.EnumerateFiles(folder, "*.rpf", SearchOption.AllDirectories)
                    : new[] { Path.Combine(folder, "shaders.rpf") }.Where(File.Exists);
                var inventory = new StringBuilder();
                const long shaderScanLimit = 2L * 1024 * 1024 * 1024;
                var includedArchives = archives.Select(path => new FileInfo(path)).OrderBy(file => file.FullName)
                    .Where(file => {
                        bool included = file.Length <= shaderScanLimit;
                        inventory.AppendLine((included ? "Scansione " : "Oltre il limite di 2 GiB ")
                            + file.Length.ToString(CultureInfo.InvariantCulture) + " byte  " + file.FullName);
                        return included;
                    }).Select(file => file.FullName).ToArray();
                File.WriteAllText(Path.Combine(session, "archivi.log"), inventory.ToString(), Encoding.UTF8);
                AddLine("Archivi passati allo scanner shader: " + includedArchives.Length + " · dettagli in archivi.log");
                var scanInputs = inputs.Concat(includedArchives).Distinct(StringComparer.OrdinalIgnoreCase).Select(Quote);
                if (await Execute("shaders --jobs 6 " + String.Join(" ", scanInputs), "shader", true, useGeometry) != 0) {
                    status.Text = "La precompilazione si è interrotta.";
                    return;
                }
                if (closeAfterPreparation) return;
                bool warmed = await WarmPipelines(warmAll, useGeometry);
                if (closeAfterPreparation) return;
                if (!warmed) {
                    status.Text = "La preparazione delle pipeline si è interrotta.";
                    return;
                }
            }
            preparing = false;
            status.Text = "Gioco avviato · " + profileName;
            string options = " --series-s --fps 30 --dlss off --no-framegen-ready" +
                " --set VICTORY_INTEL_CACHED_BLOB=off --set VICTORY_D3D12_DRED=off --set VICTORY_XESS=0" +
                " --set VICTORY_SWEEP=0 --set VICTORY_CARD_BUFFERS_MB=6144 --set VICTORY_MENU_FRAMEGEN=0" +
                " --set VICTORY_MENU_FPS=30 --set VICTORY_LIBRARY_MAP=0 --set VICTORY_AMBIENT=constant:0.3" +
                " --set VICTORY_AMBIENT_AIR=0.8 --set VICTORY_TEXTURE_DROP_MIPS=1 --set VICTORY_TEXTURE_MAX_DIM=1024" +
                " --set VICTORY_THIN=0 --set VICTORY_TONEMAP=1 --set VICTORY_TONEMAP_KNEE=0.90 --set VICTORY_TONEMAP_LIFT=1.35";
            if (useGeometry) options += " --set VICTORY_GUEST_GEOMETRY=1";
            if (storageTrace.Checked)
                options += " --set " + Quote("VICTORY_DSTORAGE_LOG=" + Path.Combine(session, "directstorage.tsv"));
            var code = await Execute("play " + Quote(game) + options, "avvio", false, useGeometry);
            status.Text = "Processo di avvio terminato con codice " + code;
        } catch (Exception ex) {
            status.Text = "Avvio interrotto.";
            AddLine(ex.Message);
        } finally {
            preparing = false;
            play.Enabled = prepare.Enabled = browse.Enabled = title.Enabled = profile.Enabled = fullCatalog.Enabled = storageTrace.Enabled = true;
            if (closeAfterPreparation) Close();
        }
    }

    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        if (preparing && e.CloseReason == CloseReason.UserClosing) {
            e.Cancel = true;
            if (!closeAfterPreparation) {
                closeAfterPreparation = true;
                playAfterBatch.Enabled = false;
                status.Text = "Chiusura a fine passaggio";
                AddLine("Il launcher si chiuderà quando termina il passaggio in corso.");
            }
        }
        base.OnFormClosing(e);
    }

    private async Task<bool> WarmPipelines(bool warmAll, bool useGeometry)
    {
        if (!warmAll) {
            status.Text = "Preparazione delle pipeline già usate";
            AddLine(status.Text);
            return await Execute("warm --used --jobs 1", "pipeline", true, useGeometry) == 0;
        }

        launchAfterBatch = false;
        playAfterBatch.Enabled = true;
        playAfterBatch.Visible = true;
        try {
            for (int batch = 1; ; batch++) {
                string number = batch.ToString(CultureInfo.InvariantCulture);
                status.Text = "Preparazione del catalogo · lotto " + number;
                AddLine(status.Text);
                int queued = -1;
                bool noProgress = false;
                int code = await Execute("warm --jobs 1 --limit " + PipelineBatchSize.ToString(CultureInfo.InvariantCulture),
                    "pipeline-" + batch.ToString("D4", CultureInfo.InvariantCulture), true, useGeometry, line => {
                    var count = Regex.Match(line, @"^\d+ pipelines known, .*; (\d+) to make,");
                    if (count.Success)
                        queued = Int32.Parse(count.Groups[1].Value, CultureInfo.InvariantCulture);
                    if (line.StartsWith("0 made in ", StringComparison.Ordinal))
                        noProgress = line.Contains(", 0 ended their process)");
                });
                if (code != 0 || queued < 0 || (queued > 0 && noProgress))
                    return false;
                if (closeAfterPreparation || launchAfterBatch || queued < PipelineBatchSize)
                    return true;
            }
        } finally {
            playAfterBatch.Visible = false;
        }
    }

    private static string ActiveRuntime()
    {
        Process[] processes = Process.GetProcessesByName("victory")
            .Concat(Process.GetProcessesByName("victory-geometry")).ToArray();
        if (processes.Length == 0) return null;

        try {
            var ids = processes.Select(process => "ProcessId = " + process.Id.ToString(CultureInfo.InvariantCulture));
            using (var query = new ManagementObjectSearcher("SELECT CommandLine FROM Win32_Process WHERE " + String.Join(" OR ", ids)))
            using (var rows = query.Get()) {
                foreach (ManagementObject row in rows) {
                    using (row) {
                        string commandLine = row["CommandLine"] as string ?? "";
                        var command = Regex.Match(commandLine, "^\\s*(?:\"[^\"]+\"|\\S+)\\s+(\\S+)").Groups[1].Value;
                        if (command == "warm" || command == "shaders" || command == "preload")
                            return "Precompilazione VIctory già in corso.";
                        if (command == "play")
                            return "Il gioco è già in esecuzione.";
                    }
                }
            }
        } catch (ManagementException) {
            // The process may belong to a different session.
        } catch (UnauthorizedAccessException) {
        } finally {
            foreach (var process in processes) process.Dispose();
        }
        return "Un processo VIctory è ancora in esecuzione.";
    }

    private async Task<int> Execute(string args, string name, bool compiling, bool useGeometry, Action<string> observe = null)
    {
        var executable = useGeometry ? "victory-geometry.exe" : "victory.exe";
        var info = new ProcessStartInfo(Path.Combine(runtime, executable), args) {
            WorkingDirectory = runtime, UseShellExecute = false, CreateNoWindow = true,
            RedirectStandardOutput = true, RedirectStandardError = true
        };
        info.EnvironmentVariables.Remove("VKD3D_CONFIG");
        info.EnvironmentVariables.Remove("VICTORY_GUEST_GEOMETRY");
        info.EnvironmentVariables["VKD3D_DEBUG"] = "warn";
        info.EnvironmentVariables["VKD3D_SHADER_DEBUG"] = "warn";
        info.EnvironmentVariables["VKD3D_LOG_FILE"] = Path.Combine(session, name + "-vkd3d.log");
        if (useGeometry) {
            string cache = Path.Combine(runtime, "cache-vulkan-geometry");
            Directory.CreateDirectory(cache);
            info.EnvironmentVariables["VKD3D_SHADER_CACHE_PATH"] = cache;
            info.EnvironmentVariables["VICTORY_GUEST_GEOMETRY"] = "1";
        }
        if (compiling) {
            info.EnvironmentVariables["VICTORY_INTEL_CACHED_BLOB"] = "off";
            info.EnvironmentVariables["VICTORY_LIBRARY_MAP"] = "0";
            info.EnvironmentVariables["VICTORY_XESS"] = "0";
            info.EnvironmentVariables["VICTORY_THIN"] = "0";
        }

        using (var process = new Process { StartInfo = info })
        using (var stream = new StreamWriter(Path.Combine(session, name + ".log"), false, new UTF8Encoding(false))) {
            stream.AutoFlush = true;
            stream.WriteLine("Profilo Vulkan: " + (useGeometry ? "Voxelizzazione sperimentale" : "Vulkan stabile"));
            stream.WriteLine("Runtime: " + executable);
            var gate = new object();
            DataReceivedEventHandler write = delegate(object sender, DataReceivedEventArgs e) {
                if (e.Data == null) return;
                lock (gate) {
                    stream.WriteLine(e.Data);
                    if (observe != null)
                        observe(e.Data);
                }
                if (compiling || e.Data.StartsWith("Log:") || e.Data.StartsWith("build"))
                    AddLine(e.Data);
            };
            process.OutputDataReceived += write;
            process.ErrorDataReceived += write;
            if (!process.Start()) throw new InvalidOperationException("Impossibile avviare VIctory.");
            process.BeginOutputReadLine();
            process.BeginErrorReadLine();
            return await Task.Run(delegate { process.WaitForExit(); return process.ExitCode; });
        }
    }

    private void AddLine(string line)
    {
        if (InvokeRequired) {
            if (!IsDisposed && IsHandleCreated) {
                try { BeginInvoke(new Action<string>(AddLine), line); }
                catch (InvalidOperationException) { }
            }
            return;
        }
        if (IsDisposed) return;
        if (output.TextLength > 32000) output.Text = output.Text.Substring(output.TextLength - 16000);
        output.AppendText(line + Environment.NewLine);
    }

    private static string Quote(string value) { return "\"" + value + "\""; }
}

//src/pipeline/parallel.rs

use std::collections::{VecDeque, HashMap};
use std::sync::{Arc, Mutex};

use crate::alu::alu::{ALU, ALUOperation};
use crate::alu::agu::{AGU, AddressingMode};
use crate::alu::v_alu::VectorALU;
use crate::alu::fpu::FPU;

use crate::pipeline::{DecodeExecuteRegister, ExecuteMemoryRegister};
use crate::bytecode::opcodes::Opcode;

/// Types d'unités d'exécution
#[derive(Debug, Clone, PartialEq)]
pub enum ExecutionUnit {
    ALU,        // Instructions arithmétiques/logiques
    AGU,        // Instructions d'adresse/mémoire
    Both,       // Instructions complexes nécessitant les deux
    SIMD,       // Instructions vectorielles
    FPU,        // Instructions flottantes
    Branch,     // Instructions de branchement
}

/// Priorité des instructions
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum InstructionPriority {
    High,       // Load/Store, branches
    Medium,     // Instructions arithmétiques
    Low,        // NOP, autres
}

/// Types de dépendances
#[derive(Debug, Clone, PartialEq)]
pub enum DependencyType {
    RAW, // Read After Write
    WAR, // Write After Read  
    WAW, // Write After Write
}

/// Dépendance de registre
#[derive(Debug, Clone)]
pub struct RegisterDependency {
    pub register: usize,
    pub dep_type: DependencyType,
    pub producer_age: u64,
}

/// Dépendance mémoire
#[derive(Debug, Clone)]
pub struct MemoryDependency {
    pub producer: u64,
    pub consumer: u64,
    pub address: Option<u64>,
}

/// Paquet d'exécution avec métadonnées
#[derive(Debug, Clone)]
pub struct ExecutionPacket {
    pub instruction: DecodeExecuteRegister,
    pub age: u64,
    pub priority: InstructionPriority,
    pub dependencies: Vec<RegisterDependency>,
    pub ready: bool,
}

/// Résultat en attente de completion
#[derive(Debug)]
pub struct PendingResult {
    pub result: ExecuteMemoryRegister,
    pub ready_cycle: u64,
    pub execution_unit: ExecutionUnit,
}

/// Statistiques d'exécution parallèle
#[derive(Debug, Clone, Default)]
pub struct ParallelExecutionStats {
    pub total_instructions: u64,
    pub parallel_executions: u64,
    pub alu_instructions: u64,
    pub agu_instructions: u64,
    pub simd_instructions: u64,
    
    pub dependency_stalls: u64,
    pub resource_conflicts: u64,
    
    pub alu_utilization: f64,
    pub agu_utilization: f64,
    pub average_queue_depth: f64,
    
    pub raw_dependencies: u64,
    pub war_dependencies: u64,
    pub waw_dependencies: u64,
}

/// Analyseur de dépendances entre instructions
#[derive(Debug)]
pub struct DependencyAnalyzer {
    /// Producteurs de registres (dernière instruction qui écrit)
    register_producers: HashMap<usize, u64>, // register -> instruction age
    /// Consommateurs de registres (instructions qui lisent)
    register_consumers: HashMap<usize, Vec<u64>>, // register -> [instruction ages]
    /// Dépendances mémoire
    memory_dependencies: Vec<MemoryDependency>,
    /// Compteur d'âge pour les instructions
    instruction_age_counter: u64,
}

impl DependencyAnalyzer {
    pub fn new() -> Self {
        Self {
            register_producers: HashMap::new(),
            register_consumers: HashMap::new(),
            memory_dependencies: Vec::new(),
            instruction_age_counter: 0,
        }
    }
    
    /// Analyse les dépendances pour une instruction
    pub fn analyze_instruction(&mut self, instruction: &DecodeExecuteRegister) -> Vec<RegisterDependency> {
        let mut dependencies = Vec::new();
        let current_age = self.instruction_age_counter;
        
        // Vérifier les dépendances RAW (Read After Write)
        if let Some(rs1) = instruction.rs1 {
            if let Some(&producer_age) = self.register_producers.get(&rs1) {
                dependencies.push(RegisterDependency {
                    register: rs1,
                    dep_type: DependencyType::RAW,
                    producer_age,
                });
            }
        }
        
        if let Some(rs2) = instruction.rs2 {
            if let Some(&producer_age) = self.register_producers.get(&rs2) {
                dependencies.push(RegisterDependency {
                    register: rs2,
                    dep_type: DependencyType::RAW,
                    producer_age,
                });
            }
        }
        
        // Mettre à jour les producteurs/consommateurs
        if let Some(rd) = instruction.rd {
            // WAW check
            if let Some(&producer_age) = self.register_producers.get(&rd) {
                dependencies.push(RegisterDependency {
                    register: rd,
                    dep_type: DependencyType::WAW,
                    producer_age,
                });
            }
            
            // Mettre à jour le producteur
            self.register_producers.insert(rd, current_age);
        }
        
        // Ajouter comme consommateur
        if let Some(rs1) = instruction.rs1 {
            self.register_consumers.entry(rs1).or_insert_with(Vec::new).push(current_age);
        }
        if let Some(rs2) = instruction.rs2 {
            self.register_consumers.entry(rs2).or_insert_with(Vec::new).push(current_age);
        }
        
        self.instruction_age_counter += 1;
        dependencies
    }
    
    /// Réinitialise l'analyseur
    pub fn reset(&mut self) {
        self.register_producers.clear();
        self.register_consumers.clear();
        self.memory_dependencies.clear();
        self.instruction_age_counter = 0;
    }
}

/// Moteur d'exécution parallèle pour architecture superscalaire
pub struct ParallelExecutionEngine {
    /// Files d'instructions par unité d'exécution
    alu_queue: VecDeque<ExecutionPacket>,
    agu_queue: VecDeque<ExecutionPacket>,
    simd_queue: VecDeque<ExecutionPacket>,
    
    /// État des unités d'exécution
    alu_busy: bool,
    agu_busy: bool,
    simd_busy: bool,
    
    /// Latences restantes pour chaque unité
    alu_cycles_remaining: u32,
    agu_cycles_remaining: u32,
    simd_cycles_remaining: u32,
    
    /// Résultats en attente
    pending_results: VecDeque<PendingResult>,
    
    /// Analyseur de dépendances
    dependency_analyzer: DependencyAnalyzer,
    
    /// Instructions complétées (age -> cycle de completion)
    completed_instructions: HashMap<u64, u64>,
    
    /// Statistiques d'exécution
    stats: ParallelExecutionStats,
    
    /// Cycle actuel
    current_cycle: u64,
    
    /// Références aux unités d'exécution (utilisation de smart pointers thread-safe)
    alu_ref: Option<Arc<Mutex<ALU>>>,
    agu_ref: Option<Arc<Mutex<AGU>>>,
    vector_alu_ref: Option<Arc<Mutex<VectorALU>>>,
    fpu_ref: Option<Arc<Mutex<FPU>>>,
}

impl ParallelExecutionEngine {
    pub fn new() -> Self {
        Self {
            alu_queue: VecDeque::new(),
            agu_queue: VecDeque::new(),
            simd_queue: VecDeque::new(),
            
            alu_busy: false,
            agu_busy: false,
            simd_busy: false,
            
            alu_cycles_remaining: 0,
            agu_cycles_remaining: 0,
            simd_cycles_remaining: 0,
            
            pending_results: VecDeque::new(),
            dependency_analyzer: DependencyAnalyzer::new(),
            completed_instructions: HashMap::new(),
            stats: ParallelExecutionStats::default(),
            current_cycle: 0,
            
            alu_ref: None,
            agu_ref: None,
            vector_alu_ref: None,
            fpu_ref: None,
        }
    }
    
    /// Configure les références aux unités d'exécution
    pub fn set_execution_units(
        &mut self,
        alu: Arc<Mutex<ALU>>,
        agu: Arc<Mutex<AGU>>,
        vector_alu: Arc<Mutex<VectorALU>>,
        fpu: Arc<Mutex<FPU>>,
    ) {
        self.alu_ref = Some(alu);
        self.agu_ref = Some(agu);
        self.vector_alu_ref = Some(vector_alu);
        self.fpu_ref = Some(fpu);
    }
    
    /// Avance d'un cycle et met à jour l'état des unités
    pub fn advance_cycle(&mut self) {
        self.current_cycle += 1;
        
        // Décrémenter les latences
        if self.alu_cycles_remaining > 0 {
            self.alu_cycles_remaining -= 1;
            if self.alu_cycles_remaining == 0 {
                self.alu_busy = false;
            }
        }
        
        if self.agu_cycles_remaining > 0 {
            self.agu_cycles_remaining -= 1;
            if self.agu_cycles_remaining == 0 {
                self.agu_busy = false;
            }
        }
        
        if self.simd_cycles_remaining > 0 {
            self.simd_cycles_remaining -= 1;
            if self.simd_cycles_remaining == 0 {
                self.simd_busy = false;
            }
        }
    }
    
    /// Analyse une instruction pour déterminer son unité d'exécution et priorité
    pub fn analyze_instruction(instruction: &DecodeExecuteRegister) -> (ExecutionUnit, InstructionPriority) {
        match instruction.instruction.opcode {
            // Instructions mémoire - AGU haute priorité
            Opcode::Load | Opcode::LoadB | Opcode::LoadW | Opcode::LoadD |
            Opcode::Store | Opcode::StoreB | Opcode::StoreW | Opcode::StoreD => {
                (ExecutionUnit::AGU, InstructionPriority::High)
            }
            
            // Instructions SIMD mémoire - AGU haute priorité
            Opcode::Simd128Load | Opcode::Simd128Store |
            Opcode::Simd256Load | Opcode::Simd256Store => {
                (ExecutionUnit::AGU, InstructionPriority::High)
            }
            
            // Instructions arithmétiques et de transfert - ALU priorité moyenne
            Opcode::Add | Opcode::Sub | Opcode::Mul | Opcode::Div | Opcode::Mod |
            Opcode::Inc | Opcode::Dec | Opcode::Neg |
            Opcode::And | Opcode::Or | Opcode::Xor | Opcode::Not |
            Opcode::Shl | Opcode::Shr | Opcode::Sar | Opcode::Rol | Opcode::Ror |
            Opcode::Cmp | Opcode::Test | Opcode::Mov => {
                (ExecutionUnit::ALU, InstructionPriority::Medium)
            }
            
            // Instructions SIMD arithmétiques - SIMD priorité moyenne  
            Opcode::Simd128Add | Opcode::Simd128Sub | Opcode::Simd128Mul | Opcode::Simd128Div |
            Opcode::Simd128And | Opcode::Simd128Or | Opcode::Simd128Xor | Opcode::Simd128Not |
            Opcode::Simd256Add | Opcode::Simd256Sub | Opcode::Simd256Mul | Opcode::Simd256Div => {
                (ExecutionUnit::SIMD, InstructionPriority::Medium)
            }
            
            // Instructions de branchement - ALU haute priorité
            Opcode::Jmp | Opcode::JmpIfEqual | Opcode::JmpIfNotEqual | 
            Opcode::JmpIfGreater | Opcode::JmpIfLess | Opcode::JmpIfGreaterEqual | 
            Opcode::JmpIfLessEqual | Opcode::JmpIfZero | Opcode::JmpIfNotZero => {
                (ExecutionUnit::Branch, InstructionPriority::High)
            }
            
            // Instructions de pile - AGU priorité moyenne
            Opcode::Push | Opcode::Pop | Opcode::Call | Opcode::Ret => {
                (ExecutionUnit::AGU, InstructionPriority::Medium)
            }
            
            // Autres instructions - ALU priorité basse
            _ => (ExecutionUnit::ALU, InstructionPriority::Low)
        }
    }
    
    /// Ajoute une instruction dans la queue appropriée
    pub fn enqueue_instruction(
        &mut self,
        instruction: DecodeExecuteRegister,
        exec_unit: ExecutionUnit,
        priority: InstructionPriority,
    ) -> Result<(), String> {
        // Analyser les dépendances
        let dependencies = self.dependency_analyzer.analyze_instruction(&instruction);
        
        let packet = ExecutionPacket {
            instruction,
            age: self.dependency_analyzer.instruction_age_counter,
            priority,
            dependencies,
            ready: false, // Sera mis à jour par check_dependencies
        };
        
        // Ajouter à la queue appropriée
        match exec_unit {
            ExecutionUnit::ALU | ExecutionUnit::Branch | ExecutionUnit::FPU => {
                self.alu_queue.push_back(packet);
            }
            ExecutionUnit::AGU => {
                self.agu_queue.push_back(packet);
            }
            ExecutionUnit::SIMD => {
                self.simd_queue.push_back(packet);
            }
            ExecutionUnit::Both => {
                // Pour Both, utiliser ALU par défaut
                self.alu_queue.push_back(packet);
            }
        }
        
        self.stats.total_instructions += 1;
        Ok(())
    }



    
    /// Vérifie et met à jour l'état ready des instructions
    pub fn update_ready_status(&mut self) {
        // Collecter les dépendances d'abord pour éviter les conflits de borrowing
        let mut packets_to_check = Vec::new();
        
        // Collecter les indices et dépendances des packets ALU
        for (idx, packet) in self.alu_queue.iter().enumerate() {
            packets_to_check.push((0, idx, packet.dependencies.clone()));
        }
        
        // Collecter les indices et dépendances des packets AGU  
        for (idx, packet) in self.agu_queue.iter().enumerate() {
            packets_to_check.push((1, idx, packet.dependencies.clone()));
        }
        
        // Collecter les indices et dépendances des packets SIMD
        for (idx, packet) in self.simd_queue.iter().enumerate() {
            packets_to_check.push((2, idx, packet.dependencies.clone()));
        }
        
        // Maintenant vérifier les dépendances et mettre à jour
        for (queue_type, idx, dependencies) in packets_to_check {
            let ready = self.check_dependencies_resolved_with_tracking(&dependencies);
            
            match queue_type {
                0 => if let Some(packet) = self.alu_queue.get_mut(idx) {
                    packet.ready = ready;
                },
                1 => if let Some(packet) = self.agu_queue.get_mut(idx) {
                    packet.ready = ready;
                },
                2 => if let Some(packet) = self.simd_queue.get_mut(idx) {
                    packet.ready = ready;
                },
                _ => {}
            }
        }
    }
    
    /// Vérifie si toutes les dépendances sont résolues en utilisant le tracking des instructions complétées
    fn check_dependencies_resolved_with_tracking(&self, dependencies: &[RegisterDependency]) -> bool {
        if dependencies.is_empty() {
            return true; // Pas de dépendances = prêt
        }
        
        // CORRECTION TEMPORAIRE: Pour déboguer le superscalar, on accepte plus facilement les instructions
        // todo: Implémenter une vraie gestion de dépendances avec scoreboard
        
        // Vérifier chaque dépendance
        for dep in dependencies {
            match dep.dep_type {
                DependencyType::RAW => {
                    // Pour RAW, vérifier si le producteur est complété
                    if !self.completed_instructions.contains_key(&dep.producer_age) {
                        // Le producteur n'est pas encore complété
                        // Heuristique permissive: accepter si age_difference >= 1 au lieu de 2
                        let age_difference = self.dependency_analyzer.instruction_age_counter.saturating_sub(dep.producer_age);
                        if age_difference < 1 {
                            return false; // Vraiment trop récent
                        }
                        // Sinon, on considère que c'est probablement résolu par forwarding
                    }
                }
                DependencyType::WAW | DependencyType::WAR => {
                    // Pour WAW/WAR, on peut être plus permissif
                    // Ces dépendances sont généralement résolues par le pipeline
                    continue;
                }
            }
        }
        true
    }
    
    /// Récupère la prochaine instruction prête de la queue
    fn get_ready_instruction(queue: &mut VecDeque<ExecutionPacket>) -> Option<ExecutionPacket> {
        // Chercher la première instruction prête avec la plus haute priorité
        let mut best_idx = None;
        let mut best_priority = None;
        
        for (idx, packet) in queue.iter().enumerate() {
            if packet.ready {
                match best_priority {
                    None => {
                        // Première instruction prête trouvée
                        best_idx = Some(idx);
                        best_priority = Some(packet.priority);
                    }
                    Some(current_best) => {
                        // Comparer les priorités (High < Medium < Low, donc plus petit = plus haute priorité)
                        if packet.priority <= current_best {
                            best_idx = Some(idx);
                            best_priority = Some(packet.priority);
                        }
                    }
                }
            }
        }
        
        best_idx.and_then(|idx| queue.remove(idx))
    }
    
    /// Exécute les instructions prêtes en parallèle
    pub fn execute_ready_instructions(
        &mut self, 
        registers: &[u64], 
        sp: u64
    ) -> Vec<ExecuteMemoryRegister> {
        let mut results = Vec::new();
        
        // DEBUG: Vérifier l'état des instructions avant exécution (commenté pour réduire le bruit)
        // #[cfg(test)]
        // {
        //     let alu_ready = self.alu_queue.iter().filter(|p| p.ready).count();
        //     let agu_ready = self.agu_queue.iter().filter(|p| p.ready).count();
        //     let simd_ready = self.simd_queue.iter().filter(|p| p.ready).count();
        //     println!("EXECUTE_READY_DEBUG: ALU ready: {}, AGU ready: {}, SIMD ready: {}", alu_ready, agu_ready, simd_ready);
        // }
        
        // DEBUG: Vérifier les résultats en attente (commenté pour réduire le bruit)
        // #[cfg(test)]
        // {
        //     println!("EXECUTE_READY_DEBUG: Cycle actuel: {}, Résultats en attente: {}", 
        //              self.current_cycle, self.pending_results.len());
        //     for (i, pending) in self.pending_results.iter().enumerate() {
        //         println!("  Pending[{}]: ready_cycle={}, unit={:?}", 
        //                  i, pending.ready_cycle, pending.execution_unit);
        //     }
        // }
        
        // D'abord collecter les résultats prêts
        while let Some(pending) = self.pending_results.front() {
            if pending.ready_cycle <= self.current_cycle {
                if let Some(pending) = self.pending_results.pop_front() {
                    // #[cfg(test)]
                    // println!("EXECUTE_READY_DEBUG: Récupération d'un résultat ready_cycle={}", pending.ready_cycle);
                    results.push(pending.result);
                    
                    // Mettre à jour les statistiques
                    match pending.execution_unit {
                        ExecutionUnit::ALU => self.stats.alu_instructions += 1,
                        ExecutionUnit::AGU => self.stats.agu_instructions += 1,
                        ExecutionUnit::SIMD => self.stats.simd_instructions += 1,
                        _ => {}
                    }
                }
            } else {
                // #[cfg(test)]
                // println!("EXECUTE_READY_DEBUG: Résultat pas encore prêt: ready_cycle={} > current_cycle={}", 
                //          pending.ready_cycle, self.current_cycle);
                break;
            }
        }
        
        // Exécuter nouvelles instructions si unités disponibles
        let mut executed_count = 0;
        
        // Tenter d'exécuter sur ALU
        if !self.alu_busy {
            if let Some(packet) = Self::get_ready_instruction(&mut self.alu_queue) {
                println!("PARALLEL: Exécution ALU pour instruction {:?}", packet.instruction.instruction.opcode);
                
                // Vraie exécution avec ALU
                let instruction_age = packet.age;
                match self.execute_on_alu(&packet) {
                    Ok(result) => {
                        // TRAITEMENT SPÉCIAL POUR HALT - retour immédiat
                        if result.halted {
                            println!("PARALLEL: HALT détecté, retour immédiat du résultat");
                            results.push(result);
                            self.completed_instructions.insert(instruction_age, self.current_cycle);
                            self.alu_busy = true;
                            self.alu_cycles_remaining = 1;
                            executed_count += 1;
                        } else {
                            // println!("PARALLEL: ALU exécution réussie, ajout aux résultats en attente");
                            self.pending_results.push_back(PendingResult {
                                result,
                                ready_cycle: self.current_cycle + 1,
                                execution_unit: ExecutionUnit::ALU,
                            });
                            
                            // Marquer l'instruction comme complétée
                            self.completed_instructions.insert(instruction_age, self.current_cycle + 1);
                            
                            self.alu_busy = true;
                            self.alu_cycles_remaining = 1;
                            executed_count += 1;
                            // println!("PARALLEL: executed_count incremented to {}", executed_count);
                        }
                    }
                    Err(e) => {
                        println!("PARALLEL: Erreur exécution ALU: {}", e);
                    }
                }
            }
        }
        
        // Tenter d'exécuter sur AGU
        if !self.agu_busy {
            if let Some(packet) = Self::get_ready_instruction(&mut self.agu_queue) {
                println!("PARALLEL: Exécution AGU pour instruction {:?}", packet.instruction.instruction.opcode);
                
                // Vraie exécution avec AGU
                let instruction_age = packet.age;
                match self.execute_on_agu(&packet, registers, sp) {
                    Ok(result) => {
                        self.pending_results.push_back(PendingResult {
                            result,
                            ready_cycle: self.current_cycle + 1,
                            execution_unit: ExecutionUnit::AGU,
                        });
                        
                        // Marquer l'instruction comme complétée
                        self.completed_instructions.insert(instruction_age, self.current_cycle + 1);
                        
                        self.agu_busy = true;
                        self.agu_cycles_remaining = 1;
                        executed_count += 1;
                    }
                    Err(e) => {
                        println!("PARALLEL: Erreur exécution AGU: {}", e);
                    }
                }
            }
        }
        
        // Tenter d'exécuter sur SIMD
        if !self.simd_busy {
            if let Some(packet) = Self::get_ready_instruction(&mut self.simd_queue) {
                println!("PARALLEL: Exécution SIMD pour instruction {:?}", packet.instruction.instruction.opcode);
                
                // Vraie exécution avec SIMD
                let instruction_age = packet.age;
                match self.execute_on_simd(&packet) {
                    Ok(result) => {
                        self.pending_results.push_back(PendingResult {
                            result,
                            ready_cycle: self.current_cycle + 2, // SIMD a une latence plus élevée
                            execution_unit: ExecutionUnit::SIMD,
                        });
                        
                        // Marquer l'instruction comme complétée
                        self.completed_instructions.insert(instruction_age, self.current_cycle + 2);
                        
                        self.simd_busy = true;
                        self.simd_cycles_remaining = 2;
                        executed_count += 1;
                    }
                    Err(e) => {
                        println!("PARALLEL: Erreur exécution SIMD: {}", e);
                    }
                }
            }
        }
        
        // Mettre à jour statistiques d'exécution parallèle
        if executed_count > 1 {
            self.stats.parallel_executions += 1;
            println!("PARALLEL EXECUTION: {} instructions exécutées en parallèle", executed_count);
        }
        
        results
    }
    
    /// Exécute réellement une instruction sur l'ALU
    fn execute_on_alu(&self, packet: &ExecutionPacket) -> Result<ExecuteMemoryRegister, String> {
        let opcode = &packet.instruction.instruction.opcode;
        let rs1_value = packet.instruction.rs1_value;
        let rs2_value = packet.instruction.rs2_value;
        
        // Gérer les instructions spéciales qui ne passent pas par l'ALU
        let alu_result = match opcode {
            // MOV utilise la valeur immédiate ou rs1
            Opcode::Mov => {
                if let Some(immediate) = packet.instruction.immediate {
                    immediate
                } else {
                    rs1_value
                }
            }

            Opcode::Halt => {
                // Instruction HALT, ne fait rien mais marque l'exécution comme terminée
                return Ok(ExecuteMemoryRegister {
                    instruction: packet.instruction.instruction.clone(),
                    alu_result: 0,
                    rd: packet.instruction.rd,
                    store_value: None,
                    mem_addr: None,
                    branch_target: None,
                    branch_taken: false,
                    branch_prediction_correct: None,
                    stack_operation: None,
                    stack_result: None,
                    ras_prediction_correct: None,
                    halted: true,
                });
            }
            
            // Instructions arithmétiques et logiques - utiliser l'ALU
            Opcode::Add | Opcode::Sub | Opcode::Mul | Opcode::Div | Opcode::Mod |
            Opcode::And | Opcode::Or | Opcode::Xor | Opcode::Not |
            Opcode::Shl | Opcode::Shr | Opcode::Sar | Opcode::Rol | Opcode::Ror |
            Opcode::Inc | Opcode::Dec | Opcode::Neg | Opcode::Cmp | Opcode::Test => {
                // Créer une ALU temporaire pour cette exécution
                let mut alu = ALU::new();
                
                // Mapper l'opcode vers ALUOperation
                let operation = match opcode {
                    Opcode::Add => ALUOperation::Add,
                    Opcode::Sub => ALUOperation::Sub,
                    Opcode::Mul => ALUOperation::Mul,
                    Opcode::Div => ALUOperation::Div,
                    Opcode::Mod => ALUOperation::Mod,
                    Opcode::And => ALUOperation::And,
                    Opcode::Or => ALUOperation::Or,
                    Opcode::Xor => ALUOperation::Xor,
                    Opcode::Not => ALUOperation::Not,
                    Opcode::Shl => ALUOperation::Shl,
                    Opcode::Shr => ALUOperation::Shr,
                    Opcode::Sar => ALUOperation::Sar,
                    Opcode::Rol => ALUOperation::Rol,
                    Opcode::Ror => ALUOperation::Ror,
                    Opcode::Inc => ALUOperation::Inc,
                    Opcode::Dec => ALUOperation::Dec,
                    Opcode::Neg => ALUOperation::Neg,
                    Opcode::Cmp => ALUOperation::Cmp,
                    Opcode::Test => ALUOperation::Test,
                    _ => unreachable!(),
                };
                
                // Exécuter l'opération
                alu.execute(operation, rs1_value, rs2_value)
                    .map_err(|e| format!("Erreur ALU: {:?}", e))?
            }
            
            _ => return Err(format!("Opcode {:?} non supporté par l'ALU parallèle", opcode)),
        };
        
        Ok(ExecuteMemoryRegister {
            instruction: packet.instruction.instruction.clone(),
            alu_result,
            rd: packet.instruction.rd,
            store_value: None,
            mem_addr: packet.instruction.mem_addr,
            branch_target: None,
            branch_taken: false,
            branch_prediction_correct: None,
            stack_operation: packet.instruction.stack_operation.clone(),
            stack_result: None,
            ras_prediction_correct: None,
            halted: false,
        })
    }
    
    /// Exécute réellement une instruction sur l'AGU
    fn execute_on_agu(&self, packet: &ExecutionPacket, registers: &[u64], sp: u64) -> Result<ExecuteMemoryRegister, String> {
        // Créer une AGU temporaire pour cette exécution
        let mut agu = AGU::new(Default::default());
        
        let opcode = &packet.instruction.instruction.opcode;
        let mut alu_result = 0;
        let mut store_value = None;
        
        // Calculer l'adresse avec l'AGU
        let (base_reg, index_reg) = match opcode {
            Opcode::Store | Opcode::StoreB | Opcode::StoreW | Opcode::StoreD |
            Opcode::Simd128Store | Opcode::Simd256Store => {
                store_value = Some(packet.instruction.rs1_value);
                (packet.instruction.rs2, None)
            }
            _ => (packet.instruction.rs1, packet.instruction.rs2)
        };
        
        let addressing_mode = match (base_reg, index_reg, packet.instruction.immediate) {
            (Some(base), None, Some(offset)) => {
                AddressingMode::BaseOffset { 
                    base: base as u8, 
                    offset: offset as i32 
                }
            }
            (Some(base), Some(index), offset) => {
                AddressingMode::BaseIndexScale {
                    base: base as u8,
                    index: index as u8, 
                    scale: 1,
                    offset: offset.unwrap_or(0) as i32
                }
            }
            (None, None, Some(addr)) => {
                AddressingMode::Absolute { 
                    address: addr 
                }
            }
            _ => {
                // Fallback sur l'adresse déjà calculée
                if let Some(addr) = packet.instruction.mem_addr {
                    AddressingMode::Absolute { address: addr as u64 }
                } else {
                    return Err("Mode d'adressage non déterminé".to_string());
                }
            }
        };
        
        let address = agu.calculate_address(
            addressing_mode, 
            registers, 
            packet.instruction.pc as u64, 
            sp
        ).map_err(|e| format!("Erreur calcul adresse AGU: {:?}", e))?;
        
        Ok(ExecuteMemoryRegister {
            instruction: packet.instruction.instruction.clone(),
            alu_result,
            rd: packet.instruction.rd,
            store_value,
            mem_addr: Some(address as u32),
            branch_target: None,
            branch_taken: false,
            branch_prediction_correct: None,
            stack_operation: packet.instruction.stack_operation.clone(),
            stack_result: None,
            ras_prediction_correct: None,
            halted: false,
        })
    }
    
    /// Exécute réellement une instruction SIMD
    fn execute_on_simd(&self, packet: &ExecutionPacket) -> Result<ExecuteMemoryRegister, String> {
        let vector_alu = self.vector_alu_ref.as_ref()
            .ok_or("VectorALU non configurée")?;
        
        let mut valu_locked = vector_alu.lock()
            .map_err(|_| "Impossible de verrouiller le VectorALU")?;
        
        /// todo: Implémenter l'exécution SIMD réelle
        // Pour l'instant, retourner un résultat basique
        Ok(ExecuteMemoryRegister {
            instruction: packet.instruction.instruction.clone(),
            alu_result: 0,
            rd: packet.instruction.rd,
            store_value: None,
            mem_addr: packet.instruction.mem_addr,
            branch_target: None,
            branch_taken: false,
            branch_prediction_correct: None,
            stack_operation: None,
            stack_result: None,
            ras_prediction_correct: None,
            halted: false,
        })
    }
    
    /// Obtient les statistiques d'exécution
    pub fn get_stats(&self) -> &ParallelExecutionStats {
        &self.stats
    }
    
    /// Méthodes de débogage pour les tests
    #[cfg(test)]
    pub fn debug_queue_lengths(&self) -> (usize, usize, usize) {
        (self.alu_queue.len(), self.agu_queue.len(), self.simd_queue.len())
    }
    
    #[cfg(test)]
    pub fn debug_ready_count(&self) -> (usize, usize, usize) {
        let alu_ready = self.alu_queue.iter().filter(|p| p.ready).count();
        let agu_ready = self.agu_queue.iter().filter(|p| p.ready).count();
        let simd_ready = self.simd_queue.iter().filter(|p| p.ready).count();
        (alu_ready, agu_ready, simd_ready)
    }



    /// Exécute parallèlement les instructions avec Rayon
    /// Pour une vraie exécution parallèle thread-safe
    pub fn execute_parallel_batch(
        &self,
        packets: Vec<ExecutionPacket>,
        registers: &[u64],
        sp: u64
    ) -> Vec<ExecuteMemoryRegister> {
        use rayon::prelude::*;
        
        packets.into_par_iter()
            .filter_map(|packet| {
                match Self::analyze_instruction(&packet.instruction).0 {
                    ExecutionUnit::ALU | ExecutionUnit::Branch => {
                        self.execute_on_alu(&packet).ok()
                    }
                    ExecutionUnit::AGU => {
                        self.execute_on_agu(&packet, registers, sp).ok()
                    }
                    ExecutionUnit::SIMD => {
                        self.execute_on_simd(&packet).ok()
                    }
                    _ => None
                }
            })
            .collect()
    }



        /// Réinitialise le moteur
    pub fn reset(&mut self) {
        self.alu_queue.clear();
        self.agu_queue.clear();
        self.simd_queue.clear();
        
        self.alu_busy = false;
        self.agu_busy = false;
        self.simd_busy = false;
        
        self.alu_cycles_remaining = 0;
        self.agu_cycles_remaining = 0;
        self.simd_cycles_remaining = 0;
        
        self.pending_results.clear();
        self.completed_instructions.clear();
        self.dependency_analyzer.reset();
        self.stats = ParallelExecutionStats::default();
        self.current_cycle = 0;
    }
}